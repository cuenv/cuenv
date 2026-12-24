//! Resolve and apply tool activation.

#[cfg(test)]
use super::ToolActivationStep;
use super::path_index::ToolPathIndex;
use super::{ToolActivationOperation, ToolActivationSource};
use crate::Platform;
use cuenv_core::{Error, Result};
use cuenv_manifest::lockfile::Lockfile;
use std::path::{Path, PathBuf};

/// A resolved activation step with a concrete value to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedToolActivationStep {
    /// Environment variable to mutate.
    pub var: String,
    /// Mutation operation.
    pub op: ToolActivationOperation,
    /// Separator for joining values.
    pub separator: String,
    /// Resolved value (already joined using `separator`).
    pub value: String,
}

/// Options for resolving tool activation.
#[derive(Debug, Clone)]
pub struct ToolActivationResolveOptions<'options> {
    /// Lockfile containing tools and activation config.
    pub lockfile: &'options Lockfile,
    /// Absolute path to the loaded lockfile.
    pub lockfile_path: &'options Path,
    /// Target platform to resolve against.
    pub platform: Platform,
    /// Cache directory for provider-backed tools.
    pub cache_dir: PathBuf,
}

impl<'options> ToolActivationResolveOptions<'options> {
    /// Create options using current platform and default cache directory.
    #[must_use]
    pub fn new(lockfile: &'options Lockfile, lockfile_path: &'options Path) -> Self {
        Self {
            lockfile,
            lockfile_path,
            platform: Platform::current(),
            cache_dir: crate::default_cache_dir(),
        }
    }

    /// Override platform.
    #[must_use]
    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    /// Override cache directory.
    #[must_use]
    pub fn with_cache_dir(mut self, cache_dir: PathBuf) -> Self {
        self.cache_dir = cache_dir;
        self
    }
}

/// Validate lockfile activation configuration for the selected platform.
///
/// # Errors
///
/// Returns an error when:
/// - an explicit activation step has an empty variable name
/// - a per-tool reference targets an unknown tool
/// - a per-tool reference targets a Nix tool on this platform (unsupported in v1)
pub fn validate_tool_activation(options: &ToolActivationResolveOptions<'_>) -> Result<()> {
    if options.lockfile.tools.is_empty() {
        return Ok(());
    }

    // Auto-inferred mode: no explicit activation config required.
    if options.lockfile.tools_activation.is_empty() {
        return Ok(());
    }

    let platform_key = options.platform.to_string();

    for step in &options.lockfile.tools_activation {
        if step.var.trim().is_empty() {
            return Err(Error::configuration(
                "Tool activation entry has an empty `var` value.",
            ));
        }

        match &step.from {
            ToolActivationSource::ToolBinDir { tool }
            | ToolActivationSource::ToolLibDir { tool } => {
                let Some(locked_tool) = options.lockfile.tools.get(tool) else {
                    return Err(Error::configuration(format!(
                        "Tool activation references unknown tool '{}'.",
                        tool
                    )));
                };

                if let Some(platform_data) = locked_tool.platforms.get(&platform_key)
                    && platform_data.provider == "nix"
                {
                    return Err(Error::configuration(format!(
                        "Tool activation per-tool references do not support Nix tools yet ('{}'). \
                         Use allBinDirs/allLibDirs instead.",
                        tool
                    )));
                }
            }
            ToolActivationSource::AllBinDirs | ToolActivationSource::AllLibDirs => {}
        }
    }

    Ok(())
}

/// Resolve configured tool activation steps to concrete values for the selected platform.
///
/// # Errors
///
/// Returns validation errors from [`validate_tool_activation`].
pub fn resolve_tool_activation(
    options: &ToolActivationResolveOptions<'_>,
) -> Result<Vec<ResolvedToolActivationStep>> {
    let path_index = ToolPathIndex::collect(options)?;
    if options.lockfile.tools_activation.is_empty() {
        let mut resolved = vec![
            ResolvedToolActivationStep {
                var: "PATH".to_string(),
                op: ToolActivationOperation::Prepend,
                separator: ":".to_string(),
                value: join_paths(&path_index.all_bin_dirs, ":"),
            },
            ResolvedToolActivationStep {
                var: "DYLD_LIBRARY_PATH".to_string(),
                op: ToolActivationOperation::Prepend,
                separator: ":".to_string(),
                value: join_paths(&path_index.all_lib_dirs, ":"),
            },
            ResolvedToolActivationStep {
                var: "LD_LIBRARY_PATH".to_string(),
                op: ToolActivationOperation::Prepend,
                separator: ":".to_string(),
                value: join_paths(&path_index.all_lib_dirs, ":"),
            },
            ResolvedToolActivationStep {
                var: "CPATH".to_string(),
                op: ToolActivationOperation::Prepend,
                separator: ":".to_string(),
                value: join_paths(&path_index.all_include_dirs, ":"),
            },
            ResolvedToolActivationStep {
                var: "PKG_CONFIG_PATH".to_string(),
                op: ToolActivationOperation::Prepend,
                separator: ":".to_string(),
                value: join_paths(&path_index.all_pkgconfig_dirs, ":"),
            },
        ];
        for (var, value) in &path_index.file_env_exports {
            resolved.push(ResolvedToolActivationStep {
                var: var.clone(),
                op: ToolActivationOperation::Set,
                separator: ":".to_string(),
                value: value.to_string_lossy().to_string(),
            });
        }
        return Ok(resolved);
    }

    validate_tool_activation(options)?;
    let mut resolved = Vec::with_capacity(options.lockfile.tools_activation.len());

    for step in &options.lockfile.tools_activation {
        let paths = match &step.from {
            ToolActivationSource::AllBinDirs => path_index.all_bin_dirs.clone(),
            ToolActivationSource::AllLibDirs => path_index.all_lib_dirs.clone(),
            ToolActivationSource::ToolBinDir { tool } => path_index
                .tool_bin_dirs
                .get(tool)
                .cloned()
                .unwrap_or_default(),
            ToolActivationSource::ToolLibDir { tool } => path_index
                .tool_lib_dirs
                .get(tool)
                .cloned()
                .unwrap_or_default(),
        };

        resolved.push(ResolvedToolActivationStep {
            var: step.var.clone(),
            op: step.op.clone(),
            separator: step.separator.clone(),
            value: join_paths(&paths, &step.separator),
        });
    }

    Ok(resolved)
}

/// Apply a resolved activation step against the current value.
///
/// Returns `None` for no-op mutations (prepend/append with empty resolved value).
#[must_use]
pub fn apply_resolved_tool_activation(
    current: Option<&str>,
    step: &ResolvedToolActivationStep,
) -> Option<String> {
    match step.op {
        ToolActivationOperation::Set => Some(step.value.clone()),
        ToolActivationOperation::Prepend => {
            if step.value.is_empty() {
                return None;
            }
            match current {
                Some(existing) if !existing.is_empty() => {
                    Some(format!("{}{}{}", step.value, step.separator, existing))
                }
                _ => Some(step.value.clone()),
            }
        }
        ToolActivationOperation::Append => {
            if step.value.is_empty() {
                return None;
            }
            match current {
                Some(existing) if !existing.is_empty() => {
                    Some(format!("{}{}{}", existing, step.separator, step.value))
                }
                _ => Some(step.value.clone()),
            }
        }
    }
}

fn join_paths(paths: &[PathBuf], separator: &str) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(separator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_manifest::lockfile::{LockedTool, LockedToolPlatform, Lockfile};
    use std::collections::BTreeMap;
    use std::fs;

    fn current_platform_key() -> String {
        Platform::current().to_string()
    }

    /// Lay out `files` the way a fetch of `locked` for the current platform
    /// would (relative to its cache entry, `true` for the executable ones) and
    /// record them. Returns the entry's directory.
    fn fetched(
        cache_dir: &std::path::Path,
        tool: (&str, &str),
        locked: &LockedToolPlatform,
        files: &[(&str, bool)],
    ) -> std::path::PathBuf {
        let source = locked.to_tool_source().unwrap();
        let platform = current_platform_key();
        let entry = crate::ToolCacheEntry::new(&crate::ToolCacheKey {
            cache_root: cache_dir,
            name: tool.0,
            version: tool.1,
            platform: &platform,
            source: &source,
        });
        let mut produced = Vec::new();
        for (relative, executable) in files {
            let path = entry.dir().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"content").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if *executable { 0o755 } else { 0o644 };
                fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            produced.push((path, *executable));
        }
        let files: Vec<_> = produced
            .iter()
            .map(|(path, executable)| crate::ProducedFile {
                path,
                executable: *executable,
            })
            .collect();
        entry.commit(&files, None).unwrap();
        entry.dir().to_path_buf()
    }

    fn github_jq() -> LockedToolPlatform {
        LockedToolPlatform {
            provider: "github".to_string(),
            digest: "sha256:abc".to_string(),
            source: serde_json::json!({
                "type": "github",
                "repo": "jqlang/jq",
                "tag": "jq-1.7.1",
                "asset": "jq",
            }),
            size: None,
            dependencies: vec![],
        }
    }

    #[test]
    fn test_validate_missing_activation_is_allowed() {
        let platform_key = current_platform_key();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "jq".to_string(),
            LockedTool {
                version: "1.7.1".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "github".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({
                            "type": "github",
                            "repo": "jqlang/jq",
                            "tag": "jq-1.7.1",
                            "asset": "jq-macos-arm64",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let options = ToolActivationResolveOptions::new(&lockfile, &lockfile_path);
        let result = validate_tool_activation(&options);

        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_rejects_per_tool_nix_reference() {
        let platform_key = current_platform_key();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "rust".to_string(),
            LockedTool {
                version: "1.0.0".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "nix".to_string(),
                        digest: "sha256:def".to_string(),
                        source: serde_json::json!({
                            "type": "nix",
                            "flake": "nixpkgs",
                            "package": "rustc",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );
        lockfile.tools_activation = vec![ToolActivationStep {
            var: "PATH".to_string(),
            op: ToolActivationOperation::Prepend,
            separator: ":".to_string(),
            from: ToolActivationSource::ToolBinDir {
                tool: "rust".to_string(),
            },
        }];

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let options = ToolActivationResolveOptions::new(&lockfile, &lockfile_path);
        let result = validate_tool_activation(&options);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("do not support Nix tools")
        );
    }

    #[test]
    fn test_collect_with_failing_nix_profile_lookup_still_collects_non_nix_tools() {
        let platform_key = current_platform_key();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "jq".to_string(),
            LockedTool {
                version: "1.7.1".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "github".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({
                            "type": "github",
                            "repo": "jqlang/jq",
                            "tag": "jq-1.7.1",
                            "asset": "jq",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");
        let bin_dir = fetched(
            &cache_dir,
            ("jq", "1.7.1"),
            &github_jq(),
            &[("bin/jq", true)],
        )
        .join("bin");

        let options =
            ToolActivationResolveOptions::new(&lockfile, &lockfile_path).with_cache_dir(cache_dir);
        let index = ToolPathIndex::collect_with(&options, |_| {
            Err(Error::configuration("Could not determine cache directory"))
        })
        .unwrap();

        assert_eq!(index.all_bin_dirs, vec![bin_dir.clone()]);
        assert_eq!(index.tool_bin_dirs.get("jq"), Some(&vec![bin_dir]));
    }

    #[test]
    fn test_collect_discovers_only_this_images_cache_entry() {
        let platform_key = current_platform_key();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "mytool".to_string(),
            LockedTool {
                version: "0.18.0".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "oci".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({
                            "type": "oci",
                            "image": "ghcr.io/example/mytool:0.18.0",
                            "path": "/usr/local/bin/mytool",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");
        let locked = lockfile.tools["mytool"].platforms[&current_platform_key()].clone();
        let digest_dir = fetched(
            &cache_dir,
            ("mytool", "0.18.0"),
            &locked,
            &[("mytool", true)],
        );
        // The same binary name pulled from another image is not this tool.
        let other = LockedToolPlatform {
            source: serde_json::json!({
                "type": "oci",
                "image": "ghcr.io/someone-else/mytool:0.18.0",
                "path": "/usr/local/bin/mytool",
            }),
            ..locked
        };
        fetched(
            &cache_dir,
            ("mytool", "0.18.0"),
            &other,
            &[("mytool", true)],
        );

        let options =
            ToolActivationResolveOptions::new(&lockfile, &lockfile_path).with_cache_dir(cache_dir);
        let index = ToolPathIndex::collect(&options).unwrap();

        assert_eq!(index.all_bin_dirs, vec![digest_dir.clone()]);
        assert_eq!(index.tool_bin_dirs.get("mytool"), Some(&vec![digest_dir]));
    }

    #[test]
    fn test_collect_discovers_default_provider_cache_layout() {
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "mytool".to_string(),
            LockedTool {
                version: "1.2.3".to_string(),
                platforms: BTreeMap::from([(
                    current_platform_key(),
                    LockedToolPlatform {
                        provider: "url".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({}),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");
        let locked = lockfile.tools["mytool"].platforms[&current_platform_key()].clone();
        let tool_dir = fetched(
            &cache_dir,
            ("mytool", "1.2.3"),
            &locked,
            &[
                ("bin/mytool", true),
                ("mytool", true),
                ("lib/libmytool.so", false),
                ("include/mytool.h", false),
                ("lib/pkgconfig/mytool.pc", false),
            ],
        );
        let bin_dir = tool_dir.join("bin");
        let lib_dir = tool_dir.join("lib");
        let include_dir = tool_dir.join("include");
        let pkgconfig_dir = lib_dir.join("pkgconfig");

        let options =
            ToolActivationResolveOptions::new(&lockfile, &lockfile_path).with_cache_dir(cache_dir);
        let index = ToolPathIndex::collect(&options).unwrap();

        assert_eq!(index.all_bin_dirs, vec![bin_dir.clone(), tool_dir.clone()]);
        assert_eq!(index.all_lib_dirs, vec![lib_dir.clone()]);
        assert_eq!(index.all_include_dirs, vec![include_dir]);
        assert_eq!(index.all_pkgconfig_dirs, vec![pkgconfig_dir]);
        assert_eq!(
            index.tool_bin_dirs.get("mytool"),
            Some(&vec![bin_dir, tool_dir])
        );
        assert_eq!(index.tool_lib_dirs.get("mytool"), Some(&vec![lib_dir]));
    }

    #[test]
    fn test_collect_with_failing_nix_profile_lookup_skips_nix_tools() {
        let platform_key = current_platform_key();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "jq".to_string(),
            LockedTool {
                version: "1.7.1".to_string(),
                platforms: BTreeMap::from([(
                    platform_key.clone(),
                    LockedToolPlatform {
                        provider: "github".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({
                            "type": "github",
                            "repo": "jqlang/jq",
                            "tag": "jq-1.7.1",
                            "asset": "jq",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );
        lockfile.tools.insert(
            "rust".to_string(),
            LockedTool {
                version: "1.85.0".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "nix".to_string(),
                        digest: "sha256:def".to_string(),
                        source: serde_json::json!({
                            "type": "nix",
                            "flake": "nixpkgs",
                            "package": "rustc",
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");
        let bin_dir = fetched(
            &cache_dir,
            ("jq", "1.7.1"),
            &github_jq(),
            &[("bin/jq", true)],
        )
        .join("bin");

        let options =
            ToolActivationResolveOptions::new(&lockfile, &lockfile_path).with_cache_dir(cache_dir);
        let index = ToolPathIndex::collect_with(&options, |_| {
            Err(Error::configuration("Could not determine cache directory"))
        })
        .unwrap();

        assert_eq!(index.all_bin_dirs, vec![bin_dir.clone()]);
        assert_eq!(index.tool_bin_dirs.get("jq"), Some(&vec![bin_dir]));
        assert!(!index.tool_bin_dirs.contains_key("rust"));
        assert_eq!(index.all_lib_dirs, [] as [std::path::PathBuf; 0]);
    }

    #[test]
    fn test_resolve_tool_activation_includes_file_env_exports() {
        let platform = Platform::current();
        let platform_key = platform.to_string();
        let platform_key_for_test = platform_key.clone();
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "foundationdb".to_string(),
            LockedTool {
                version: "7.3.63".to_string(),
                platforms: BTreeMap::from([(
                    platform_key,
                    LockedToolPlatform {
                        provider: "github".to_string(),
                        digest: "sha256:abc".to_string(),
                        source: serde_json::json!({
                            "type": "github",
                            "repo": "apple/foundationdb",
                            "tag": "7.3.63",
                            "asset": "FoundationDB.pkg",
                            "extract": [
                                {"kind": "bin", "path": "bin/fdbcli"},
                                {"kind": "lib", "path": "lib/libfdb_c.dylib", "env": "FDB_CLIENT_LIB"},
                                {"kind": "file", "path": "etc/fdb.cluster", "env": "FDB_CLUSTER_FILE"},
                                {"kind": "include", "path": "include/foundationdb/fdb_c.h"},
                                {"kind": "pkgconfig", "path": "lib/pkgconfig/foundationdb.pc"}
                            ],
                        }),
                        size: None,
                        dependencies: vec![],
                    },
                )]),
            },
        );

        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");
        let locked = lockfile.tools["foundationdb"].platforms[&platform_key_for_test].clone();
        let tool_dir = fetched(
            &cache_dir,
            ("foundationdb", "7.3.63"),
            &locked,
            &[
                ("bin/fdbcli", true),
                ("lib/libfdb_c.dylib", false),
                ("files/fdb.cluster", false),
                ("include/fdb_c.h", false),
                ("lib/pkgconfig/foundationdb.pc", false),
            ],
        );
        let bin_dir = tool_dir.join("bin");
        let lib_dir = tool_dir.join("lib");
        let files_dir = tool_dir.join("files");
        let include_dir = tool_dir.join("include");
        let pkgconfig_dir = lib_dir.join("pkgconfig");

        let options = ToolActivationResolveOptions::new(&lockfile, &lockfile_path)
            .with_platform(platform)
            .with_cache_dir(cache_dir);
        let steps = resolve_tool_activation(&options).unwrap();

        assert!(
            steps
                .iter()
                .any(|step| step.var == "PATH" && step.value == bin_dir.to_string_lossy())
        );
        assert!(steps.iter().any(|step| {
            step.var == "FDB_CLIENT_LIB"
                && step.op == ToolActivationOperation::Set
                && step.value == lib_dir.join("libfdb_c.dylib").to_string_lossy()
        }));
        assert!(steps.iter().any(|step| {
            step.var == "FDB_CLUSTER_FILE"
                && step.op == ToolActivationOperation::Set
                && step.value == files_dir.join("fdb.cluster").to_string_lossy()
        }));
        assert!(
            steps
                .iter()
                .any(|step| step.var == "CPATH" && step.value == include_dir.to_string_lossy())
        );
        assert!(steps.iter().any(|step| {
            step.var == "PKG_CONFIG_PATH" && step.value == pkgconfig_dir.to_string_lossy()
        }));
    }

    #[test]
    fn test_collect_ignores_files_that_a_fetch_of_this_tool_did_not_leave() {
        let mut lockfile = Lockfile::new();
        lockfile.tools.insert(
            "jq".to_string(),
            LockedTool {
                version: "1.7.1".to_string(),
                platforms: BTreeMap::from([(current_platform_key(), github_jq())]),
            },
        );
        let temp = tempfile::tempdir().unwrap();
        let lockfile_path = temp.path().join("cuenv.lock");
        let cache_dir = temp.path().join("cache");

        // A directory of the layout earlier cuenv versions used, an entry of
        // the same name and version from another repository, and a hit whose
        // binary lost its executable bit.
        let old = cache_dir.join("github/jq/1.7.1/bin");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("jq"), "whatever was there").unwrap();
        let other = LockedToolPlatform {
            source: serde_json::json!({
                "type": "github",
                "repo": "someone/else",
                "tag": "jq-1.7.1",
                "asset": "jq",
            }),
            ..github_jq()
        };
        fetched(&cache_dir, ("jq", "1.7.1"), &other, &[("bin/jq", true)]);

        let options = ToolActivationResolveOptions::new(&lockfile, &lockfile_path)
            .with_cache_dir(cache_dir.clone());
        let index = ToolPathIndex::collect(&options).unwrap();
        assert!(index.all_bin_dirs.is_empty(), "{:?}", index.all_bin_dirs);
        assert!(index.tool_bin_dirs.is_empty());

        // Its own entry is found, until the binary stops being executable.
        let entry_dir = fetched(
            &cache_dir,
            ("jq", "1.7.1"),
            &github_jq(),
            &[("bin/jq", true)],
        );
        let index = ToolPathIndex::collect(&options).unwrap();
        assert_eq!(index.all_bin_dirs, vec![entry_dir.join("bin")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                entry_dir.join("bin/jq"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            let index = ToolPathIndex::collect(&options).unwrap();
            assert_eq!(index.all_bin_dirs, [] as [std::path::PathBuf; 0]);
        }
    }

    #[test]
    fn test_apply_activation_operations() {
        let set_step = ResolvedToolActivationStep {
            var: "PATH".to_string(),
            op: ToolActivationOperation::Set,
            separator: ":".to_string(),
            value: "/a:/b".to_string(),
        };
        let prepend_step = ResolvedToolActivationStep {
            var: "PATH".to_string(),
            op: ToolActivationOperation::Prepend,
            separator: ":".to_string(),
            value: "/tools".to_string(),
        };
        let append_step = ResolvedToolActivationStep {
            var: "PATH".to_string(),
            op: ToolActivationOperation::Append,
            separator: ":".to_string(),
            value: "/tail".to_string(),
        };

        let set_value = apply_resolved_tool_activation(None, &set_step).unwrap();
        assert_eq!(set_value, "/a:/b");

        let prepend_value =
            apply_resolved_tool_activation(Some("/usr/bin"), &prepend_step).unwrap();
        assert_eq!(prepend_value, "/tools:/usr/bin");

        let append_value = apply_resolved_tool_activation(Some("/usr/bin"), &append_step).unwrap();
        assert_eq!(append_value, "/usr/bin:/tail");
    }
}
