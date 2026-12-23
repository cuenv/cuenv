//! Which stored directory a task output on disk was last written from.
//!
//! A cache hit restores a task's outputs into the workspace. For a directory
//! like `node_modules` that means writing every file of it again, though it was
//! written from the same stored directory the last time and nothing has asked
//! for it to change. A stamp records, beside the cache and not in the
//! workspace, that the directory at a path holds exactly the contents of one
//! stored tree. A hit that finds a stamp for the tree it is about to restore,
//! and the directory still in place, leaves it alone.
//!
//! A stamp also records the directory's fingerprint, taken right after it was
//! written: every name, kind, size, modification time and mode beneath it. A
//! directory that was edited, added to or pruned since no longer matches, so
//! the hit restores it and the workspace agrees with what downstream tasks are
//! told the directory holds. The check reads metadata only, never contents, so
//! it stays cheap for a directory the size of `node_modules`.

use super::output_ledger::fingerprint;
use cuenv_cas::{ActionResult, Digest};
use sha2::{Digest as _, Sha256};
use std::path::{Path, PathBuf};

/// Stamps kept under one cache root.
#[derive(Debug, Clone)]
pub struct OutputStamps {
    directory: PathBuf,
}

impl OutputStamps {
    /// Stamps stored beneath `cache_root`.
    #[must_use]
    pub fn new(cache_root: &Path) -> Self {
        Self {
            directory: cache_root.join("output-stamps"),
        }
    }

    /// Whether `place`, a directory, is stamped as written from `tree` and
    /// still looks exactly as it did when it was written.
    #[must_use]
    pub fn is_current(&self, place: &Path, tree: &Digest) -> bool {
        let is_directory = std::fs::symlink_metadata(place).is_ok_and(|metadata| metadata.is_dir());
        if !is_directory {
            return false;
        }
        let Ok(stamped) = std::fs::read_to_string(self.file_for(place)) else {
            return false;
        };
        let mut lines = stamped.lines();
        lines.next() == Some(tree.hash.as_str())
            && lines
                .next()
                .is_some_and(|recorded| fingerprint(place).as_deref() == Some(recorded))
    }

    /// Record that `place` was written from `tree`. A stamp that cannot be
    /// written only means the directory is restored again next time.
    pub fn record(&self, place: &Path, tree: &Digest) {
        let Some(print) = fingerprint(place) else {
            self.forget(place);
            return;
        };
        let file = self.file_for(place);
        let written = std::fs::create_dir_all(&self.directory).and_then(|()| {
            let staging = file.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::write(&staging, format!("{}\n{print}\n", tree.hash))?;
            std::fs::rename(&staging, &file)
        });
        if let Err(error) = written {
            tracing::debug!(place = %place.display(), %error, "could not write an output stamp");
        }
    }

    /// Record every output directory of `result`, written under `workdir`.
    pub fn record_result(&self, workdir: &Path, result: &ActionResult) {
        for directory in &result.output_directories {
            self.record(&workdir.join(&directory.path), &directory.tree_digest);
        }
    }

    /// Forget what `place` was written from.
    pub fn forget(&self, place: &Path) {
        let _ = std::fs::remove_file(self.file_for(place));
    }

    fn file_for(&self, place: &Path) -> PathBuf {
        let name = hex::encode(Sha256::digest(place.to_string_lossy().as_bytes()));
        self.directory.join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_directory_is_current_only_for_the_tree_it_was_written_from() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let place = workspace.path().join("node_modules");
        std::fs::create_dir(&place).unwrap();
        let stamps = OutputStamps::new(cache.path());
        let tree = Digest::of_bytes(b"tree");

        assert!(!stamps.is_current(&place, &tree), "nothing is stamped yet");
        stamps.record(&place, &tree);
        assert!(stamps.is_current(&place, &tree));
        assert!(!stamps.is_current(&place, &Digest::of_bytes(b"other")));
    }

    #[test]
    fn a_stamp_does_not_outlive_the_directory() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let place = workspace.path().join("node_modules");
        std::fs::create_dir(&place).unwrap();
        let stamps = OutputStamps::new(cache.path());
        let tree = Digest::of_bytes(b"tree");
        stamps.record(&place, &tree);

        std::fs::remove_dir(&place).unwrap();
        assert!(!stamps.is_current(&place, &tree));
        // A file where the directory was is not the directory.
        std::fs::write(&place, b"x").unwrap();
        assert!(!stamps.is_current(&place, &tree));
    }

    #[test]
    fn forgetting_a_stamp_makes_the_directory_stale() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let place = workspace.path().join("dist");
        std::fs::create_dir(&place).unwrap();
        let stamps = OutputStamps::new(cache.path());
        let tree = Digest::of_bytes(b"tree");
        stamps.record(&place, &tree);
        stamps.forget(&place);
        assert!(!stamps.is_current(&place, &tree));
    }

    #[test]
    fn editing_inside_a_stamped_directory_makes_the_stamp_stale() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let place = workspace.path().join("dist");
        std::fs::create_dir(&place).unwrap();
        std::fs::write(place.join("app.js"), "one").unwrap();
        let stamps = OutputStamps::new(cache.path());
        let tree = Digest::of_bytes(b"tree");
        stamps.record(&place, &tree);
        assert!(stamps.is_current(&place, &tree));

        std::fs::write(place.join("added.js"), "x").unwrap();
        assert!(!stamps.is_current(&place, &tree), "an added file");
        stamps.record(&place, &tree);
        assert!(stamps.is_current(&place, &tree));

        std::fs::write(place.join("app.js"), "much longer than before").unwrap();
        assert!(!stamps.is_current(&place, &tree), "an edited file");
    }
}
