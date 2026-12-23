//! The [`VcsHasher`] trait.

use crate::error::Result;
use crate::walker::WalkOptions;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A single input file resolved and hashed by a [`VcsHasher`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashedInput {
    /// Path relative to the workspace root, with forward slashes.
    pub relative_path: PathBuf,
    /// Absolute path on disk (canonicalized when possible).
    pub absolute_path: PathBuf,
    /// Lowercase hex SHA-256 of the file content.
    pub sha256: String,
    /// File size in bytes.
    pub size: u64,
    /// Whether the file is executable when materialized.
    pub is_executable: bool,
    /// Set when this input is a symbolic link that stays a link when it is
    /// materialized, rather than a file: the link's text, relative to the
    /// directory that holds it, with forward slashes. Such an input has no
    /// content, so `absolute_path` is the link's own path and `sha256` is
    /// empty. Only a walk asked to [`Links::Preserve`](crate::walker::Links)
    /// produces one, and [`preserve_covered_links`](crate::preserve_covered_links)
    /// decides which of them survive.
    pub link_target: Option<String>,
    /// Set when this input is a whole directory held in the content-addressed
    /// store, named by the digest of its root `Directory`, instead of one
    /// file. The directory is a task's own output, taken as the output's
    /// recorded digest and never walked. `absolute_path` is where the output
    /// sits on disk; `sha256` and `size` repeat the digest.
    pub tree: Option<TreeRoot>,
}

/// The digest of a directory in the content-addressed store.
///
/// Held as plain text so that this crate need not know the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeRoot {
    /// Lowercase hex SHA-256 of the encoded root `Directory`.
    pub hash: String,
    /// Size in bytes of the encoded root `Directory`.
    pub size_bytes: u64,
}

impl HashedInput {
    /// Whether this input is a directory held in the store.
    #[must_use]
    pub const fn is_tree(&self) -> bool {
        self.tree.is_some()
    }

    /// Whether this input is a symbolic link kept as a link.
    #[must_use]
    pub const fn is_link(&self) -> bool {
        self.link_target.is_some()
    }
}

/// A pluggable strategy for resolving glob patterns and hashing the matched
/// files.
///
/// The baseline implementation is [`walker::WalkHasher`](crate::walker::WalkHasher),
/// which walks the filesystem and streams SHA-256 over each matched file.
/// Future implementations can use a VCS (e.g. git index lookups) to skip
/// re-hashing files whose content hasn't changed.
#[async_trait]
pub trait VcsHasher: Send + Sync {
    /// Resolve `patterns` (globs, directories, or explicit file paths) and
    /// return a [`HashedInput`] for every matched file.
    ///
    /// Results are deduplicated and returned in deterministic order so the
    /// same inputs always produce the same sequence.
    ///
    /// # Errors
    ///
    /// Returns an error if a pattern is invalid or if any filesystem
    /// operation fails.
    async fn resolve_and_hash(&self, patterns: &[String]) -> Result<Vec<HashedInput>>;

    /// Resolve and hash `patterns` as [`Self::resolve_and_hash`] does, with
    /// a walk that `options` may confine, such as to the real directories
    /// of the repository for the paths of a file reference.
    ///
    /// # Errors
    ///
    /// As [`Self::resolve_and_hash`], and when a pattern cannot be resolved
    /// within what `options` allows.
    async fn resolve_and_hash_with(
        &self,
        patterns: &[String],
        options: WalkOptions,
    ) -> Result<Vec<HashedInput>>;

    /// Short, stable identifier for this implementation (e.g. `"walk"`,
    /// `"git"`). Useful for diagnostics and metrics.
    fn name(&self) -> &'static str;
}
