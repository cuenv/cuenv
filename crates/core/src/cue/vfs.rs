//! Bounded OS filesystem adapter for `rscue-loader`.
//!
//! Enforces an explicit module root boundary (so standalone directories nested
//! inside another CUE module do not accidentally inherit the parent's `cue.mod`)
//! and supports in-memory file overlays for blanking unrelated packages in an
//! exact target directory.

use super::paths::lexical_normalize;
use rscue_core::{DirEntry, FileSystem, OsFileSystem, VfsError};
use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};

/// OS-backed [`FileSystem`] bounded at an optional module root with optional file overrides.
#[derive(Clone, Debug)]
pub struct BoundedOsFileSystem {
    module_root: Option<PathBuf>,
    overlays: FxHashMap<PathBuf, String>,
}

impl BoundedOsFileSystem {
    /// Create a filesystem bounded at `module_root` with optional in-memory file overrides.
    #[must_use]
    pub fn new(module_root: Option<PathBuf>, overlays: FxHashMap<PathBuf, String>) -> Self {
        let normalized_root = module_root.map(|root| lexical_normalize(&root));
        let normalized_overlays = overlays
            .into_iter()
            .map(|(path, content)| (lexical_normalize(&path), content))
            .collect();
        Self {
            module_root: normalized_root,
            overlays: normalized_overlays,
        }
    }

    /// Hide `cue.mod` entries strictly above `self.module_root` so `find_module_root`
    /// never escapes the caller-specified module boundary.
    fn is_hidden_ancestor_cue_mod(&self, path: &Path) -> bool {
        let Some(ref root) = self.module_root else {
            return false;
        };
        let normalized = lexical_normalize(path);
        // Check if `normalized` is `<ancestor>/cue.mod` or inside it where
        // `<ancestor>` is a strict ancestor of `root`.
        let cue_mod_parent = if normalized.file_name().and_then(|n| n.to_str()) == Some("cue.mod") {
            normalized.parent()
        } else if normalized
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("cue.mod")
        {
            normalized.parent().and_then(Path::parent)
        } else {
            None
        };
        let Some(parent) = cue_mod_parent else {
            return false;
        };
        parent != root && root.starts_with(parent)
    }
}

impl FileSystem for BoundedOsFileSystem {
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError> {
        let normalized = lexical_normalize(path);
        if let Some(content) = self.overlays.get(&normalized) {
            return Ok(content.clone());
        }
        OsFileSystem.read_to_string(path)
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        let normalized = lexical_normalize(path);
        if let Some(content) = self.overlays.get(&normalized) {
            return Ok(content.as_bytes().to_vec());
        }
        OsFileSystem.read_bytes(path)
    }

    fn exists(&self, path: &Path) -> bool {
        if self.is_hidden_ancestor_cue_mod(path) {
            return false;
        }
        let normalized = lexical_normalize(path);
        if self.overlays.contains_key(&normalized) {
            return true;
        }
        OsFileSystem.exists(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        if self.is_hidden_ancestor_cue_mod(path) {
            return false;
        }
        let normalized = lexical_normalize(path);
        if self.overlays.contains_key(&normalized) {
            return false;
        }
        OsFileSystem.is_dir(path)
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        OsFileSystem.read_dir(path)
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError> {
        OsFileSystem.canonicalize(path)
    }
}
