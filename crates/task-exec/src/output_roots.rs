//! The directories tasks built in this run, by the digest they were stored under.
//!
//! A task that declares `outputs: ["node_modules"]` has those outputs captured
//! into the content-addressed store when it runs, or finds them already there
//! when it is served from the cache. Either way the store holds a digest for
//! the directory. A later task that reads the same directory as an input does
//! not need to walk and hash it again: the digest is the directory's identity,
//! the same way an action's inputs are named in a remote-execution system.
//!
//! The record lives as long as the run that made it. A directory edited after
//! the run that recorded it is not a risk, because the next run records afresh
//! before any consumer reads it.

use cuenv_cas::{ActionResult, Digest};
use cuenv_vcs::TreeRoot;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Output directories recorded during one run, by where they sit on disk.
#[derive(Debug, Clone, Default)]
pub struct OutputRoots {
    roots: Arc<Mutex<BTreeMap<PathBuf, TreeRoot>>>,
}

impl OutputRoots {
    /// Record the directories `result` holds, which a task built or restored
    /// under `workdir`. Entries stored before root digests were recorded are
    /// left out, so a consumer of one walks the directory as it always did.
    pub fn record(&self, workdir: &Path, result: &ActionResult) {
        let Ok(mut roots) = self.roots.lock() else {
            return;
        };
        for directory in &result.output_directories {
            let place = lexical(&workdir.join(&directory.path));
            match &directory.root_directory_digest {
                Some(root) => {
                    roots.insert(place, tree_root(root));
                }
                None => {
                    roots.remove(&place);
                }
            }
        }
    }

    /// The recorded digest of the directory at `path`, if a task of this run
    /// produced exactly that directory.
    #[must_use]
    pub fn get(&self, path: &Path) -> Option<TreeRoot> {
        self.roots.lock().ok()?.get(&lexical(path)).cloned()
    }
}

fn tree_root(digest: &Digest) -> TreeRoot {
    TreeRoot {
        hash: digest.hash.clone(),
        size_bytes: digest.size_bytes,
    }
}

/// `path` without `.` segments and trailing separators. Nothing is resolved
/// against the file system: both sides of a comparison are written the same
/// way, and a mismatch only means the directory is walked as before.
fn lexical(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_cas::OutputDirectory;

    fn result_with(path: &str, root: Option<Digest>) -> ActionResult {
        ActionResult {
            output_directories: vec![OutputDirectory {
                path: path.to_string(),
                tree_digest: Digest::of_bytes(b"tree"),
                root_directory_digest: root,
            }],
            ..ActionResult::default()
        }
    }

    #[test]
    fn a_recorded_directory_is_found_by_the_path_a_consumer_writes() {
        let roots = OutputRoots::default();
        let root = Digest::of_bytes(b"root");
        roots.record(
            Path::new("/ws/app"),
            &result_with("node_modules", Some(root.clone())),
        );

        let found = roots.get(Path::new("/ws/app/./node_modules")).unwrap();
        assert_eq!(found.hash, root.hash);
        assert_eq!(found.size_bytes, root.size_bytes);
        assert!(roots.get(Path::new("/ws/app/other")).is_none());
    }

    #[test]
    fn an_entry_without_a_root_digest_clears_what_was_recorded_there() {
        let roots = OutputRoots::default();
        roots.record(
            Path::new("/ws"),
            &result_with("dist", Some(Digest::of_bytes(b"a"))),
        );
        roots.record(Path::new("/ws"), &result_with("dist", None));
        assert!(roots.get(Path::new("/ws/dist")).is_none());
    }

    #[test]
    fn clones_share_one_record() {
        let roots = OutputRoots::default();
        let shared = roots.clone();
        roots.record(
            Path::new("/ws"),
            &result_with("dist", Some(Digest::of_bytes(b"a"))),
        );
        assert!(shared.get(Path::new("/ws/dist")).is_some());
    }
}
