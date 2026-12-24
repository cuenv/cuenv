//! URL tool provider for cuenv.
//!
//! Downloads development tools from arbitrary HTTP/HTTPS URLs. Supports:
//! - Template variables in URLs: `{version}`, `{os}`, `{arch}`
//! - Automatic archive extraction (zip, tar.gz, tar.xz)
//! - Path-based binary extraction from archives
//! - Typed extraction rules (bin, lib, include, pkgconfig, file)

use async_trait::async_trait;
use cuenv_core::{Result, http};
use cuenv_secrets::http as secret_http;
use cuenv_tool_archive as archive;
use cuenv_tool_runtime::{
    FetchedTool, ProducedFile, ResolvedTool, ToolCacheEntry, ToolCacheKey, ToolExtract,
    ToolOptions, ToolProvider, ToolResolveRequest, ToolSource,
};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Map archive extraction errors into core tool-resolution errors.
fn archive_err(e: &archive::ArchiveError) -> cuenv_core::Error {
    cuenv_core::Error::tool_resolution(e.to_string())
}

/// Ensure a file is executable, mapping archive errors into core errors.
fn ensure_executable_mapped(path: &Path) -> Result<()> {
    archive::ensure_executable(path).map_err(|e| archive_err(&e))
}

use std::sync::OnceLock;
use tokio::io::AsyncReadExt;
use tracing::{debug, info};

/// Tool provider for arbitrary HTTP/HTTPS URLs.
///
/// Downloads binaries or archives from any URL, supporting template expansion
/// for platform-specific asset names and paths.
pub struct UrlToolProvider {
    client: OnceLock<std::result::Result<Client, String>>,
}

impl Default for UrlToolProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UrlToolProvider {
    fn build_client() -> std::result::Result<Client, String> {
        http::ensure_rustls_crypto_provider().map_err(|err| err.to_string())?;

        secret_http::client_builder()
            .build()
            .map_err(|err| format!("Failed to create URL HTTP client: {err}"))
    }

    fn client(&self) -> Result<&Client> {
        match self.client.get_or_init(Self::build_client) {
            Ok(client) => Ok(client),
            Err(error) => Err(cuenv_core::Error::tool_resolution(error.clone())),
        }
    }

    /// Create a new URL tool provider.
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: OnceLock::new(),
        }
    }

    /// The cache entry for a resolved tool: one directory per source and
    /// platform, trusted only while what a fetch recorded still holds.
    fn cache_entry(resolved: &ResolvedTool, options: &ToolOptions) -> ToolCacheEntry {
        ToolCacheEntry::new(&ToolCacheKey {
            cache_root: &options.cache_dir(),
            name: &resolved.name,
            version: &resolved.version,
            platform: &resolved.platform.to_string(),
            source: &resolved.source,
        })
    }

    /// Download a resource from a URL.
    async fn download_url(&self, url: &str) -> Result<Vec<u8>> {
        debug!(%url, "Downloading URL asset");
        let client = self.client()?;

        let response = client.get(url).send().await.map_err(|e| {
            cuenv_core::Error::tool_resolution(format!("Failed to download from '{}': {}", url, e))
        })?;

        let status = response.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(cuenv_core::Error::tool_resolution(format!(
                    "URL '{}' not found (HTTP 404)",
                    url
                )));
            }
            return Err(cuenv_core::Error::tool_resolution(format!(
                "Failed to download from '{}': HTTP {}",
                url, status
            )));
        }

        response.bytes().await.map(|b| b.to_vec()).map_err(|e| {
            cuenv_core::Error::tool_resolution(format!(
                "Failed to read response from '{}': {}",
                url, e
            ))
        })
    }

    fn is_executable_extract(item: &ToolExtract) -> bool {
        matches!(item, ToolExtract::Bin { .. })
    }

    fn extract_source_path(item: &ToolExtract) -> &str {
        match item {
            ToolExtract::Bin { path, .. }
            | ToolExtract::Lib { path, .. }
            | ToolExtract::Include { path }
            | ToolExtract::PkgConfig { path }
            | ToolExtract::File { path, .. } => path,
        }
    }
}

#[async_trait]
impl ToolProvider for UrlToolProvider {
    fn name(&self) -> &'static str {
        "url"
    }

    fn description(&self) -> &'static str {
        "Fetch tools from arbitrary HTTP/HTTPS URLs"
    }

    fn can_handle(&self, source: &ToolSource) -> bool {
        matches!(source, ToolSource::Url { .. })
    }

    async fn resolve(&self, request: &ToolResolveRequest<'_>) -> Result<ResolvedTool> {
        let tool_name = request.tool_name;
        let version = request.version;
        let platform = request.platform;
        let config = request.config;

        let url_template = config
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| cuenv_core::Error::tool_resolution("Missing 'url' in config"))?;

        let extract: Vec<ToolExtract> = config
            .get("extract")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| {
                cuenv_core::Error::tool_resolution(format!(
                    "Invalid 'extract' in URL source config: {}",
                    e
                ))
            })?
            .unwrap_or_default();

        let path = config
            .get("path")
            .and_then(|v| v.as_str())
            .map(String::from);

        // Expand templates in URL
        let url = platform.expand_template(url_template, version);

        // Build extract list: expand templates, fall back to legacy path
        let mut expanded_extract = extract
            .iter()
            .map(|item| item.expand_template(platform, version))
            .collect::<Vec<_>>();
        if expanded_extract.is_empty()
            && let Some(path) = path.as_deref()
        {
            let expanded_path = platform.expand_template(path, version);
            if archive::path_looks_like_library(&expanded_path) {
                expanded_extract.push(ToolExtract::Lib {
                    path: expanded_path,
                    env: None,
                });
            } else {
                expanded_extract.push(ToolExtract::Bin {
                    path: expanded_path,
                    as_name: None,
                });
            }
        }

        info!(%tool_name, %url, %version, %platform, "Resolving URL tool");

        Ok(ResolvedTool {
            name: tool_name.to_string(),
            version: version.to_string(),
            platform: platform.clone(),
            source: ToolSource::Url {
                url,
                extract: expanded_extract,
            },
        })
    }

    async fn fetch(&self, resolved: &ResolvedTool, options: &ToolOptions) -> Result<FetchedTool> {
        let ToolSource::Url { url, extract } = &resolved.source else {
            return Err(cuenv_core::Error::tool_resolution(
                "UrlToolProvider received non-URL source".to_string(),
            ));
        };

        info!(
            tool = %resolved.name,
            %url,
            "Fetching URL tool"
        );

        // A hit needs what an earlier fetch of this very URL on this platform
        // recorded: files of the right type and size, executable where they
        // have to be.
        let entry = Self::cache_entry(resolved, options);
        let cache_dir = entry.dir().to_path_buf();
        if !options.force_refetch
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
        // Nothing of an earlier fetch is trusted while this one changes files.
        entry.invalidate()?;

        let data = self.download_url(url).await?;

        if extract.is_empty() {
            // Legacy behavior: single binary inferred from archive or raw file.
            let extracted = archive::extract_binary(
                &data,
                archive::ArchiveSource {
                    name: url,
                    binary_path: None,
                },
                &cache_dir,
            )
            .map_err(|e| archive_err(&e))?;
            if archive::looks_like_prefix_install(&cache_dir) {
                let primary_path =
                    archive::find_primary_binary_in_prefix(&cache_dir, &resolved.name)
                        .map_err(|e| archive_err(&e))?;
                entry.commit(
                    &[ProducedFile {
                        path: &primary_path,
                        executable: true,
                    }],
                    None,
                )?;
                let sha256 = compute_file_sha256(&primary_path).await?;
                info!(
                    tool = %resolved.name,
                    binary = ?primary_path,
                    %sha256,
                    "Fetched URL tool"
                );
                return Ok(FetchedTool {
                    name: resolved.name.clone(),
                    binary_path: primary_path,
                    sha256,
                });
            }
            let final_path = if archive::file_looks_like_library(&extracted) {
                let file_name = extracted
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&resolved.name);
                cache_dir.join("lib").join(file_name)
            } else {
                cache_dir.join("bin").join(&resolved.name)
            };
            if let Some(parent) = final_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if extracted != final_path {
                if final_path.exists() {
                    std::fs::remove_file(&final_path)?;
                }
                std::fs::rename(&extracted, &final_path)?;
            }
            if !archive::file_looks_like_library(&final_path) {
                ensure_executable_mapped(&final_path)?;
            }

            entry.commit(
                &[ProducedFile {
                    path: &final_path,
                    executable: !archive::file_looks_like_library(&final_path),
                }],
                None,
            )?;
            let sha256 = compute_file_sha256(&final_path).await?;
            info!(
                tool = %resolved.name,
                binary = ?final_path,
                %sha256,
                "Fetched URL tool"
            );
            return Ok(FetchedTool {
                name: resolved.name.clone(),
                binary_path: final_path,
                sha256,
            });
        }

        // Typed extract mode: fetch each declared artifact by path.
        let extract_dir = cache_dir.join(".extract");
        if extract_dir.exists() {
            std::fs::remove_dir_all(&extract_dir)?;
        }
        std::fs::create_dir_all(&extract_dir)?;

        let mut produced_paths: Vec<(PathBuf, bool)> = Vec::with_capacity(extract.len());
        for item in extract {
            let source_path = Self::extract_source_path(item);
            let extracted_path = archive::extract_binary(
                &data,
                archive::ArchiveSource {
                    name: url,
                    binary_path: Some(source_path),
                },
                &extract_dir,
            )
            .map_err(|e| archive_err(&e))?;
            let final_path = item.cache_target(&cache_dir, &resolved.name);
            if let Some(parent) = final_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if final_path.exists() {
                std::fs::remove_file(&final_path)?;
            }
            std::fs::rename(&extracted_path, &final_path)?;
            let executable = Self::is_executable_extract(item);
            if executable {
                ensure_executable_mapped(&final_path)?;
            }
            produced_paths.push((final_path, executable));
        }
        if extract_dir.exists() {
            let _ = std::fs::remove_dir_all(&extract_dir);
        }

        let produced: Vec<ProducedFile<'_>> = produced_paths
            .iter()
            .map(|(path, executable)| ProducedFile {
                path,
                executable: *executable,
            })
            .collect();
        entry.commit(&produced, None)?;
        let primary_path = produced_paths.first().map_or_else(
            || cache_dir.join("bin").join(&resolved.name),
            |(path, _)| path.clone(),
        );
        let sha256 = compute_file_sha256(&primary_path).await?;
        info!(
            tool = %resolved.name,
            binary = ?primary_path,
            %sha256,
            "Fetched URL tool"
        );

        Ok(FetchedTool {
            name: resolved.name.clone(),
            binary_path: primary_path,
            sha256,
        })
    }

    fn is_cached(&self, resolved: &ResolvedTool, options: &ToolOptions) -> bool {
        Self::cache_entry(resolved, options).is_cached()
    }
}

/// Compute SHA256 hash of a file.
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
mod tests;
