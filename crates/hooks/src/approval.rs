//! Configuration approval management for secure hook execution

use crate::types::{Hook, Hooks};
use crate::{Error, Result};
use chrono::{DateTime, Utc};
use fs4::tokio::AsyncFileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::fs::OpenOptions;
use tokio::io::AsyncReadExt;
use tracing::{debug, info, warn};

/// CI provider environment variables to check when detecting CI environments
const CI_VARS: &[&str] = &[
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "JENKINS_URL",
    "CIRCLECI",
    "TRAVIS",
    "BITBUCKET_PIPELINES",
    "AZURE_PIPELINES",
    "TF_BUILD",
    "DRONE",
    "TEAMCITY_VERSION",
];

/// Check if the current process is running in a CI environment.
///
/// This checks for common CI environment variables used by popular CI/CD systems:
/// - `CI` - Generic CI indicator (GitHub Actions, GitLab CI, CircleCI, Travis CI, etc.)
/// - `GITHUB_ACTIONS` - GitHub Actions
/// - `GITLAB_CI` - GitLab CI
/// - `BUILDKITE` - Buildkite
/// - `JENKINS_URL` - Jenkins
/// - `CIRCLECI` - CircleCI
/// - `TRAVIS` - Travis CI
/// - `BITBUCKET_PIPELINES` - Bitbucket Pipelines
/// - `AZURE_PIPELINES` - Azure Pipelines
/// - `TF_BUILD` - Azure DevOps / Team Foundation Build
/// - `DRONE` - Drone CI
/// - `TEAMCITY_VERSION` - TeamCity
///
/// Returns `true` if any of these environment variables are set to a truthy value.
#[must_use]
pub fn is_ci() -> bool {
    // CI detection auto-approves hooks, so an explicitly falsy value
    // (`GITHUB_ACTIONS=false`, `CI=0`) must not count as CI.
    let truthy = |var: &str| {
        std::env::var(var).is_ok_and(|value| {
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        })
    };

    // The generic CI variable first (most CI systems set this), then the
    // provider-specific ones.
    truthy("CI") || CI_VARS.iter().any(|var| truthy(var))
}

/// Manages approval of configurations before hook execution
#[derive(Debug, Clone)]
pub struct ApprovalManager {
    approval_file: PathBuf,
    approvals: HashMap<String, ApprovalRecord>,
}

impl ApprovalManager {
    /// Create a new approval manager with specified approval file
    #[must_use]
    pub fn new(approval_file: PathBuf) -> Self {
        Self {
            approval_file,
            approvals: HashMap::new(),
        }
    }

    /// Get the default approval file path.
    ///
    /// Uses platform-appropriate paths:
    /// - Linux: `~/.local/state/cuenv/approved.json`
    /// - macOS: `~/Library/Application Support/cuenv/approved.json`
    /// - Windows: `%APPDATA%\cuenv\approved.json`
    ///
    /// Can be overridden with `CUENV_APPROVAL_FILE` environment variable.
    ///
    /// # Errors
    ///
    /// Returns an error when no platform state or data directory is available.
    pub fn default_approval_file() -> Result<PathBuf> {
        // Check for CUENV_APPROVAL_FILE environment variable first
        if let Ok(approval_file) = std::env::var("CUENV_APPROVAL_FILE")
            && !approval_file.is_empty()
        {
            return Ok(PathBuf::from(approval_file));
        }

        // Use platform-appropriate paths via dirs crate
        let base = dirs::state_dir()
            .or_else(dirs::data_dir)
            .ok_or_else(|| Error::configuration("Could not determine state directory"))?;

        Ok(base.join("cuenv").join("approved.json"))
    }

    /// Create an approval manager using the default approval file.
    ///
    /// # Errors
    ///
    /// Returns an error when the default approval path cannot be determined.
    pub fn with_default_file() -> Result<Self> {
        Ok(Self::new(Self::default_approval_file()?))
    }

    /// Get approval for a specific directory
    #[must_use]
    pub fn approval(&self, directory: &str) -> Option<&ApprovalRecord> {
        let path = PathBuf::from(directory);
        let dir_key = compute_directory_key(&path);
        self.approvals.get(&dir_key)
    }

    /// Load approvals from disk with file locking.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be locked, read, or parsed.
    pub async fn load_approvals(&mut self) -> Result<()> {
        if !self.approval_file.exists() {
            debug!("No approval file found at {}", self.approval_file.display());
            // Nothing is approved once the file is gone, whatever an earlier
            // load of this manager saw.
            self.approvals.clear();
            return Ok(());
        }

        // Open file with shared lock for reading
        let mut file = OpenOptions::new()
            .read(true)
            .open(&self.approval_file)
            .await
            .map_err(|e| Error::Io {
                source: e,
                path: Some(self.approval_file.clone().into_boxed_path()),
                operation: "open".to_string(),
            })?;

        // Acquire shared lock (multiple readers allowed)
        file.lock_shared().map_err(|e| {
            Error::configuration(format!(
                "Failed to acquire shared lock on approval file: {}",
                e
            ))
        })?;

        let mut contents = String::new();
        file.read_to_string(&mut contents)
            .await
            .map_err(|e| Error::Io {
                source: e,
                path: Some(self.approval_file.clone().into_boxed_path()),
                operation: "read_to_string".to_string(),
            })?;

        // Unlock happens automatically when file is dropped
        drop(file);

        self.approvals = serde_json::from_str(&contents)
            .map_err(|e| Error::serialization(format!("Failed to parse approval file: {e}")))?;

        info!("Loaded {} approvals from file", self.approvals.len());
        Ok(())
    }

    /// Change the stored approvals in one transaction and keep the result.
    ///
    /// Another process or manager may have changed the file since this one
    /// loaded it, so nothing is written from the copy held here: under a
    /// permanent lock on a sibling file the current contents are read again,
    /// `change` is applied to them, and the result replaces the file through
    /// a uniquely named temporary file. A revocation made elsewhere is
    /// therefore never undone by a later approval made here. The file is
    /// written only when `change` altered something.
    ///
    /// # Errors
    ///
    /// Returns an error if the path is invalid, or the file cannot be locked,
    /// read, parsed or replaced. This manager's approvals are left as they
    /// were then.
    async fn update<T, F>(&mut self, change: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut HashMap<String, ApprovalRecord>) -> T + Send + 'static,
    {
        // Validate and canonicalize the approval file path to prevent path traversal
        let canonical_path = validate_and_canonicalize_path(&self.approval_file)?;
        if let Some(parent) = canonical_path.parent()
            && !parent.exists()
        {
            // Validate the parent directory path as well
            let parent_path = validate_directory_path(parent)?;
            fs::create_dir_all(&parent_path)
                .await
                .map_err(|e| Error::Io {
                    source: e,
                    path: Some(parent_path.into()),
                    operation: "create_dir_all".to_string(),
                })?;
        }

        let (value, approvals) =
            tokio::task::spawn_blocking(move || update_approval_file(&canonical_path, change))
                .await
                .map_err(|e| Error::configuration(format!("Approval update task failed: {e}")))??;
        self.approvals = approvals;
        Ok(value)
    }

    /// Check if a configuration is approved for a specific directory
    #[must_use]
    pub fn is_approved(&self, directory_path: &Path, config_hash: &str) -> bool {
        let dir_key = compute_directory_key(directory_path);

        if let Some(approval) = self.approvals.get(&dir_key)
            && approval.config_hash == config_hash
        {
            // Check if approval hasn't expired
            if let Some(expires_at) = approval.expires_at
                && Utc::now() > expires_at
            {
                warn!("Approval for {} has expired", directory_path.display());
                return false;
            }
            return true;
        }

        false
    }

    /// Approve a configuration for a specific directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the approval cannot be saved.
    pub async fn approve_config(
        &mut self,
        directory_path: &Path,
        config_hash: String,
        note: Option<String>,
    ) -> Result<()> {
        let dir_key = compute_directory_key(directory_path);
        let approval = ApprovalRecord {
            directory_path: directory_path.to_path_buf(),
            config_hash,
            approved_at: Utc::now(),
            expires_at: None, // No expiration by default
            note,
        };

        self.update(move |approvals| {
            approvals.insert(dir_key, approval);
        })
        .await?;

        info!(
            "Approved configuration for directory: {}",
            directory_path.display()
        );
        Ok(())
    }

    /// Revoke approval for a directory.
    ///
    /// # Errors
    ///
    /// Returns an error if a changed approval list cannot be saved.
    pub async fn revoke_approval(&mut self, directory_path: &Path) -> Result<bool> {
        let dir_key = compute_directory_key(directory_path);

        // Revoking something this manager never loaded still revokes what
        // another process has stored since.
        let removed = self
            .update(move |approvals| approvals.remove(&dir_key).is_some())
            .await?;
        if removed {
            info!(
                "Revoked approval for directory: {}",
                directory_path.display()
            );
        }
        Ok(removed)
    }

    /// List all approved directories
    #[must_use]
    pub fn list_approved(&self) -> Vec<&ApprovalRecord> {
        self.approvals.values().collect()
    }

    /// Clean up expired approvals.
    ///
    /// # Errors
    ///
    /// Returns an error if the updated approval list cannot be saved.
    pub async fn cleanup_expired(&mut self) -> Result<usize> {
        let now = Utc::now();
        let removed_count = self
            .update(move |approvals| {
                let initial_count = approvals.len();
                approvals.retain(|_, approval| {
                    // Keep approvals without expiration
                    approval
                        .expires_at
                        .is_none_or(|expires_at| expires_at > now)
                });
                initial_count - approvals.len()
            })
            .await?;
        if removed_count > 0 {
            info!("Cleaned up {} expired approvals", removed_count);
        }

        Ok(removed_count)
    }

    /// Check if the approvals map contains a specific directory key
    #[must_use]
    pub fn contains_key(&self, directory_path: &Path) -> bool {
        let dir_key = compute_directory_key(directory_path);
        self.approvals.contains_key(&dir_key)
    }
}

/// Read the approval file, apply `change`, and replace the file, all under an
/// exclusive lock held on a permanent sibling file.
///
/// The lock file is never replaced, so it serialises every writer in every
/// process. The temporary file has a name no other writer uses, and the
/// rename is atomic, so a reader sees the old or the new approvals and never
/// a partial file. Returns what `change` returned and the stored approvals.
fn update_approval_file<T>(
    path: &Path,
    change: impl FnOnce(&mut HashMap<String, ApprovalRecord>) -> T,
) -> Result<(T, HashMap<String, ApprovalRecord>)> {
    use fs4::fs_std::FileExt;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

    let io_error = |source: std::io::Error, path: &Path, operation: &str| Error::Io {
        source,
        path: Some(path.to_path_buf().into_boxed_path()),
        operation: operation.to_string(),
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| Error::configuration("Invalid approval file path"))?
        .to_string_lossy()
        .into_owned();

    let lock_path = path.with_file_name(format!("{file_name}.lock"));
    let mut lock_options = std::fs::OpenOptions::new();
    lock_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options
        .open(&lock_path)
        .map_err(|e| io_error(e, &lock_path, "open lock"))?;
    FileExt::lock_exclusive(&lock).map_err(|e| io_error(e, &lock_path, "lock"))?;

    let mut approvals: HashMap<String, ApprovalRecord> = match std::fs::File::open(path) {
        Ok(mut file) => {
            let mut contents = String::new();
            file.read_to_string(&mut contents)
                .map_err(|e| io_error(e, path, "read_to_string"))?;
            // An unreadable approval file approves nothing, and the update
            // replaces it: that fails closed, and leaves the user able to
            // approve again instead of stuck on a file they must delete.
            serde_json::from_str(&contents).unwrap_or_else(|error| {
                warn!(
                    path = %path.display(),
                    %error,
                    "approval file is not valid JSON; replacing it"
                );
                HashMap::new()
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(e) => return Err(io_error(e, path, "open")),
    };

    let before = approvals.clone();
    let value = change(&mut approvals);
    if approvals == before && path.exists() {
        return Ok((value, approvals));
    }

    let contents = serde_json::to_string_pretty(&approvals)
        .map_err(|e| Error::serialization(format!("Failed to serialize approvals: {e}")))?;
    let temporary = path.with_file_name(format!(
        "{file_name}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut temporary_options = std::fs::OpenOptions::new();
    temporary_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        temporary_options.mode(0o600);
    }
    let written = (|| -> std::io::Result<()> {
        let mut file = temporary_options.open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(io_error(e, path, "write"));
    }

    debug!("Saved {} approvals to file", approvals.len());
    Ok((value, approvals))
}

/// Record of an approved configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalRecord {
    /// Path to the directory
    pub directory_path: PathBuf,
    /// Hash of the approved configuration
    pub config_hash: String,
    /// When this approval was granted
    pub approved_at: DateTime<Utc>,
    /// Optional expiration time
    pub expires_at: Option<DateTime<Utc>>,
    /// Optional note about this approval
    pub note: Option<String>,
}

/// Status of approval check for a configuration
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalStatus {
    /// Configuration is approved and can be executed
    Approved,
    /// Configuration has changed and requires new approval
    RequiresApproval {
        /// The hash of the current configuration that needs approval
        current_hash: String,
    },
    /// Configuration is not approved
    NotApproved {
        /// The hash of the current configuration that is not approved
        current_hash: String,
    },
}

#[derive(Debug, Serialize)]
struct ApprovalHashInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks: Option<HooksForHash>,
}

#[derive(Debug, Serialize)]
struct HooksForHash {
    #[serde(skip_serializing_if = "Option::is_none", rename = "onEnter")]
    on_enter: Option<BTreeMap<String, Hook>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "onExit")]
    on_exit: Option<BTreeMap<String, Hook>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "prePush")]
    pre_push: Option<BTreeMap<String, Hook>>,
}

impl HooksForHash {
    fn from_hooks(hooks: &Hooks) -> Self {
        Self {
            on_enter: hooks.on_enter.as_ref().map(sorted_hooks_map),
            on_exit: hooks.on_exit.as_ref().map(sorted_hooks_map),
            pre_push: hooks.pre_push.as_ref().map(sorted_hooks_map),
        }
    }
}

fn sorted_hooks_map(map: &HashMap<String, Hook>) -> BTreeMap<String, Hook> {
    map.iter()
        .map(|(name, hook)| (name.clone(), hook.clone()))
        .collect()
}

/// Check the approval status for a configuration.
///
/// In CI environments (detected via [`is_ci`]), hooks are always auto-approved
/// since CI environments are typically non-interactive and already secured.
pub fn check_approval_status(
    manager: &ApprovalManager,
    directory_path: &Path,
    hooks: Option<&Hooks>,
) -> ApprovalStatus {
    // Auto-approve in CI environments - they are non-interactive and already secured
    if is_ci() {
        debug!(
            "Auto-approving hooks in CI environment for {}",
            directory_path.display()
        );
        return ApprovalStatus::Approved;
    }

    check_approval_status_core(manager, directory_path, hooks)
}

/// Core approval logic without CI bypass.
///
/// This function contains the actual approval checking logic and is used by tests
/// to verify behavior without CI environment interference.
fn check_approval_status_core(
    manager: &ApprovalManager,
    directory_path: &Path,
    hooks: Option<&Hooks>,
) -> ApprovalStatus {
    let current_hash = compute_approval_hash(hooks);

    if manager.is_approved(directory_path, &current_hash) {
        ApprovalStatus::Approved
    } else {
        // Check if there's an existing approval with a different hash
        if manager.contains_key(directory_path) {
            ApprovalStatus::RequiresApproval { current_hash }
        } else {
            ApprovalStatus::NotApproved { current_hash }
        }
    }
}

/// Compute a hash for approval based only on security-sensitive hooks.
///
/// Only onEnter, onExit, and prePush hooks are included since they execute arbitrary commands.
/// Changes to env vars, tasks, config settings do NOT require re-approval.
#[must_use]
pub fn compute_approval_hash(hooks: Option<&Hooks>) -> String {
    let mut hasher = Sha256::new();

    // Extract only the hooks portion for hashing
    // Treat empty hooks the same as no hooks for consistent hashing
    let hooks_for_hash = hooks.and_then(|h| {
        let hfh = HooksForHash::from_hooks(h);
        // If all fields are None, treat as no hooks
        if hfh.on_enter.is_none() && hfh.on_exit.is_none() && hfh.pre_push.is_none() {
            None
        } else {
            Some(hfh)
        }
    });
    let hooks_only = ApprovalHashInput {
        hooks: hooks_for_hash,
    };
    let canonical = serde_json::to_string(&hooks_only).unwrap_or_default();
    hasher.update(canonical.as_bytes());

    hex::encode(hasher.finalize())[..16].to_string()
}

/// Compute a directory key for the approvals map
#[must_use]
pub fn compute_directory_key(path: &Path) -> String {
    // Try to canonicalize the path for consistency
    // If canonicalization fails (e.g., path doesn't exist), use the path as-is
    let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

    let mut hasher = Sha256::new();
    hasher.update(canonical_path.to_string_lossy().as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}

/// Validate and canonicalize a path to prevent path traversal attacks
fn validate_and_canonicalize_path(path: &Path) -> Result<PathBuf> {
    // Every component kind is acceptable: parent directory references and
    // prefixes are resolved through canonicalization below.
    // If the path exists, canonicalize it
    if path.exists() {
        std::fs::canonicalize(path)
            .map_err(|e| Error::configuration(format!("Failed to canonicalize path: {}", e)))
    } else {
        // For non-existent paths, validate the parent and construct the canonical path
        if let Some(parent) = path.parent() {
            if parent.exists() {
                let canonical_parent = std::fs::canonicalize(parent).map_err(|e| {
                    Error::configuration(format!("Failed to canonicalize parent path: {}", e))
                })?;
                if let Some(file_name) = path.file_name() {
                    Ok(canonical_parent.join(file_name))
                } else {
                    Err(Error::configuration("Invalid file path"))
                }
            } else {
                // Parent doesn't exist, but we can still validate the path structure
                validate_path_structure(path)?;
                Ok(path.to_path_buf())
            }
        } else {
            validate_path_structure(path)?;
            Ok(path.to_path_buf())
        }
    }
}

/// Validate directory path for creation
fn validate_directory_path(path: &Path) -> Result<PathBuf> {
    // Check for suspicious patterns
    validate_path_structure(path)?;

    // Return the path as-is if validation passes
    Ok(path.to_path_buf())
}

/// Validate path structure for security
fn validate_path_structure(path: &Path) -> Result<()> {
    let path_str = path.to_string_lossy();

    // Check for null bytes
    if path_str.contains('\0') {
        return Err(Error::configuration("Path contains null bytes"));
    }

    // Check for suspicious patterns that might indicate path traversal attempts
    let suspicious_patterns = [
        "../../../",    // Multiple parent directory traversals
        "..\\..\\..\\", // Windows-style traversals
        "%2e%2e",       // URL-encoded parent directory
        "..;/",         // Semicolon injection
    ];

    for pattern in &suspicious_patterns {
        if path_str.contains(pattern) {
            return Err(Error::configuration(format!(
                "Path contains suspicious pattern: {}",
                pattern
            )));
        }
    }

    Ok(())
}

/// Summary of hook counts for display
#[derive(Debug, Clone)]
pub struct ConfigSummary {
    /// Whether any hooks are defined
    pub has_hooks: bool,
    /// Total number of hooks across all hook types
    pub hook_count: usize,
}

impl ConfigSummary {
    /// Create a summary from hooks
    #[must_use]
    pub fn from_hooks(hooks: Option<&Hooks>) -> Self {
        let mut summary = Self {
            has_hooks: false,
            hook_count: 0,
        };

        if let Some(hooks) = hooks {
            let on_enter_count = hooks.on_enter.as_ref().map_or(0, |map| map.len());
            let on_exit_count = hooks.on_exit.as_ref().map_or(0, |map| map.len());
            let pre_push_count = hooks.pre_push.as_ref().map_or(0, |map| map.len());
            summary.hook_count = on_enter_count + on_exit_count + pre_push_count;
            summary.has_hooks = summary.hook_count > 0;
        }

        summary
    }

    /// Get a human-readable description of the hooks
    #[must_use]
    pub fn description(&self) -> String {
        if !self.has_hooks {
            "no hooks".to_string()
        } else if self.hook_count == 1 {
            "1 hook".to_string()
        } else {
            format!("{} hooks", self.hook_count)
        }
    }
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
