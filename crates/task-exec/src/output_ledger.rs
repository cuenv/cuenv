//! Which paths a task's declared outputs demonstrably wrote.
//!
//! An output declaration such as `dist/*.js` names every file that matches it,
//! including files nobody produced: a hand-written `dist/keep.js` matches the
//! pattern as well as a built one does. Removing every match that the task did
//! not produce this time would delete the hand-written file along with the
//! stale build output.
//!
//! The ledger separates the two. After a task writes its outputs, or a cache
//! hit restores them, the ledger records beside the cache, and not in the
//! workspace, each path that was written and what it looked like afterwards. A
//! later run removes a path that the task no longer produces only when the
//! ledger lists it and it still looks the way it did when it was written. A
//! path the ledger does not list is somebody else's, and a listed path that was
//! edited since is no longer purely the task's, so both stay.
//!
//! What a path "looks like" is its fingerprint: names, kinds, sizes,
//! modification times and modes, never contents. Reading every byte of a
//! restored `node_modules` on every run would cost far more than the
//! restoration it guards, and any edit changes a size or a modification time.

use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// What the cache remembers writing, kept under one cache root.
#[derive(Debug, Clone)]
pub struct OutputLedger {
    directory: PathBuf,
}

impl OutputLedger {
    /// A ledger stored beneath `cache_root`.
    #[must_use]
    pub fn new(cache_root: &Path) -> Self {
        Self {
            directory: cache_root.join("output-ledger"),
        }
    }

    /// Record that the declaration `patterns`, resolved in `workdir`, wrote
    /// `written`, relative to `workdir`. This replaces the previous record: a
    /// path that is no longer written is no longer claimed. A ledger that
    /// cannot be written only means stale outputs are kept next time.
    pub fn record(&self, workdir: &Path, patterns: &[String], written: &[PathBuf]) {
        let entries: BTreeMap<String, String> = written
            .iter()
            .filter_map(|relative| {
                let print = fingerprint(&workdir.join(relative))?;
                Some((relative.to_str()?.to_string(), print))
            })
            .collect();
        let file = self.file_for(workdir, patterns);
        let stored = serde_json::to_vec(&entries)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                std::fs::create_dir_all(&self.directory)?;
                let staging = file.with_extension(format!("{}.tmp", std::process::id()));
                std::fs::write(&staging, bytes)?;
                std::fs::rename(&staging, &file)
            });
        if let Err(error) = stored {
            tracing::debug!(%error, "could not write the output ledger");
        }
    }

    /// The paths of `candidates` that the declaration wrote and that still look
    /// as they did when it wrote them.
    #[must_use]
    pub fn unchanged_among(
        &self,
        workdir: &Path,
        patterns: &[String],
        candidates: &[PathBuf],
    ) -> Vec<PathBuf> {
        let Some(entries) = self.read(workdir, patterns) else {
            return Vec::new();
        };
        candidates
            .iter()
            .filter(|relative| {
                relative
                    .to_str()
                    .and_then(|key| entries.get(key))
                    .is_some_and(|recorded| {
                        fingerprint(&workdir.join(relative)).as_ref() == Some(recorded)
                    })
            })
            .cloned()
            .collect()
    }

    fn read(&self, workdir: &Path, patterns: &[String]) -> Option<BTreeMap<String, String>> {
        let bytes = std::fs::read(self.file_for(workdir, patterns)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn file_for(&self, workdir: &Path, patterns: &[String]) -> PathBuf {
        let mut sorted: Vec<&str> = patterns.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let mut hasher = Sha256::new();
        hasher.update(workdir.to_string_lossy().as_bytes());
        for pattern in sorted {
            hasher.update([0]);
            hasher.update(pattern.as_bytes());
        }
        self.directory.join(hex::encode(hasher.finalize()))
    }
}

/// What the file, link or directory tree at `path` looks like, or `None` when
/// there is nothing there.
///
/// A directory's fingerprint covers everything beneath it, so a file added,
/// removed, resized, touched or re-linked anywhere inside changes it.
#[must_use]
pub fn fingerprint(path: &Path) -> Option<String> {
    let mut hasher = Sha256::new();
    describe(path, &mut hasher)?;
    Some(hex::encode(hasher.finalize()))
}

fn describe(path: &Path, hasher: &mut Sha256) -> Option<()> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        hasher.update(b"l");
        let target = std::fs::read_link(path).ok()?;
        hasher.update(target.to_string_lossy().as_bytes());
    } else if kind.is_dir() {
        hasher.update(b"d");
        let mut names = std::fs::read_dir(path)
            .ok()?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        names.sort();
        for name in names {
            hasher.update(name.as_encoded_bytes());
            hasher.update([0]);
            describe(&path.join(&name), hasher)?;
        }
    } else {
        hasher.update(b"f");
        hasher.update(metadata.len().to_le_bytes());
        if let Some(modified) = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        {
            hasher.update(modified.as_nanos().to_le_bytes());
        }
        hasher.update(mode_of(&metadata).to_le_bytes());
    }
    hasher.update([0xff]);
    Some(())
}

#[cfg(unix)]
fn mode_of(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode()
}

#[cfg(not(unix))]
fn mode_of(metadata: &std::fs::Metadata) -> u32 {
    u32::from(metadata.permissions().readonly())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::Duration;
    use tempfile::TempDir;

    fn patterns() -> Vec<String> {
        vec!["dist/*.js".to_string()]
    }

    fn write_aged(path: &Path, text: &str, age_seconds: u64) {
        std::fs::write(path, text).unwrap();
        let modified = std::time::SystemTime::now() - Duration::from_secs(age_seconds);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    #[test]
    fn a_path_is_owned_only_if_recorded_and_unchanged() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        std::fs::create_dir(workspace.path().join("dist")).unwrap();
        write_aged(&workspace.path().join("dist/built.js"), "built", 100);
        write_aged(&workspace.path().join("dist/keep.js"), "mine", 100);
        let ledger = OutputLedger::new(cache.path());
        ledger.record(
            workspace.path(),
            &patterns(),
            &[PathBuf::from("dist/built.js")],
        );

        let candidates = [
            PathBuf::from("dist/built.js"),
            PathBuf::from("dist/keep.js"),
        ];
        let owned = ledger.unchanged_among(workspace.path(), &patterns(), &candidates);
        assert_eq!(owned, vec![PathBuf::from("dist/built.js")]);

        // An edit of the same length, and a touch, both count as a change.
        write_aged(&workspace.path().join("dist/built.js"), "BUILT", 50);
        assert_eq!(
            ledger.unchanged_among(workspace.path(), &patterns(), &candidates),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn a_new_record_forgets_what_is_no_longer_written() {
        let cache = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        std::fs::create_dir(workspace.path().join("dist")).unwrap();
        write_aged(&workspace.path().join("dist/a.js"), "a", 100);
        write_aged(&workspace.path().join("dist/b.js"), "b", 100);
        let ledger = OutputLedger::new(cache.path());
        ledger.record(
            workspace.path(),
            &patterns(),
            &[PathBuf::from("dist/a.js"), PathBuf::from("dist/b.js")],
        );
        ledger.record(workspace.path(), &patterns(), &[PathBuf::from("dist/b.js")]);

        let owned = ledger.unchanged_among(
            workspace.path(),
            &patterns(),
            &[PathBuf::from("dist/a.js"), PathBuf::from("dist/b.js")],
        );
        assert_eq!(owned, vec![PathBuf::from("dist/b.js")]);
    }

    #[test]
    fn a_directory_fingerprint_sees_any_change_below_it() {
        let workspace = TempDir::new().unwrap();
        let dir = workspace.path().join("out");
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        write_aged(&dir.join("deep/file"), "one", 100);
        let before = fingerprint(&dir).unwrap();
        assert_eq!(fingerprint(&dir).unwrap(), before, "stable when untouched");

        write_aged(&dir.join("deep/file"), "two", 50);
        let edited = fingerprint(&dir).unwrap();
        assert_ne!(edited, before);

        std::fs::write(dir.join("added"), "x").unwrap();
        assert_ne!(fingerprint(&dir).unwrap(), edited);
        assert!(fingerprint(&dir.join("missing")).is_none());
    }
}
