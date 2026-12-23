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
use globset::Glob;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Output directories recorded during one run, by where they sit on disk.
#[derive(Debug, Clone, Default)]
pub struct OutputRoots {
    roots: Arc<Mutex<BTreeMap<PathBuf, TreeRoot>>>,
    declared: Arc<Mutex<BTreeMap<PathBuf, Vec<BuiltDirectory>>>>,
}

/// A directory a task built, where it sits on disk, and the digest it was
/// stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltDirectory {
    /// Where the directory lies, absolute.
    pub path: PathBuf,
    /// What it was stored as.
    pub root: TreeRoot,
}

/// What a task left under `workdir`: the output patterns it declared and the
/// result they were captured as.
#[derive(Clone, Copy)]
pub struct Built<'built> {
    /// The directory the task ran in.
    pub workdir: &'built Path,
    /// The task's `outputs`, as declared.
    pub outputs: &'built [String],
    /// What was captured.
    pub result: &'built ActionResult,
}

impl OutputRoots {
    /// Record the directories `built.result` holds, which a task built or
    /// restored under `built.workdir`. Entries stored before root digests
    /// were recorded are left out, so a consumer of one walks the directory
    /// as it always did.
    pub fn record(&self, built: Built<'_>) {
        let Built {
            workdir,
            outputs,
            result,
        } = built;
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
        drop(roots);
        self.record_declared(built.workdir, outputs, result);
    }

    /// Remember, for each output pattern, which directories it selected, but
    /// only when they are all there is to it: a pattern that also selected a
    /// file, or a directory stored without a root digest, is forgotten, and a
    /// consumer of it walks the files as it always did.
    fn record_declared(&self, workdir: &Path, outputs: &[String], result: &ActionResult) {
        let Ok(mut declared) = self.declared.lock() else {
            return;
        };
        for pattern in outputs {
            let pattern = pattern.trim();
            let key = lexical(&workdir.join(pattern));
            let selects = selector(pattern);
            let selected_file = result
                .output_files
                .iter()
                .any(|file| selects(Path::new(&file.path)));
            let mut directories = Vec::new();
            let mut whole = !selected_file;
            for directory in result
                .output_directories
                .iter()
                .filter(|directory| selects(Path::new(&directory.path)))
            {
                match &directory.root_directory_digest {
                    Some(root) => directories.push(BuiltDirectory {
                        path: lexical(&workdir.join(&directory.path)),
                        root: tree_root(root),
                    }),
                    None => whole = false,
                }
            }
            if whole {
                directories.sort_by(|a, b| a.path.cmp(&b.path));
                declared.insert(key, directories);
            } else {
                declared.remove(&key);
            }
        }
    }

    /// The directories the output pattern at `pattern` selected, when a task
    /// of this run built exactly those and nothing else.
    #[must_use]
    pub fn declared(&self, pattern: &Path) -> Option<Vec<BuiltDirectory>> {
        self.declared.lock().ok()?.get(&lexical(pattern)).cloned()
    }

    /// The recorded digest of the directory at `path`, if a task of this run
    /// produced exactly that directory.
    #[must_use]
    pub fn get(&self, path: &Path) -> Option<TreeRoot> {
        self.roots.lock().ok()?.get(&lexical(path)).cloned()
    }
}

/// Whether an output pattern selects a path of the working directory.
fn selector(pattern: &str) -> impl Fn(&Path) -> bool {
    let literal = lexical(Path::new(pattern));
    let glob = if pattern.contains(['*', '?', '[', '{']) {
        Glob::new(pattern).ok().map(|glob| glob.compile_matcher())
    } else {
        None
    };
    move |path| match &glob {
        Some(matcher) => matcher.is_match(path),
        None => lexical(path) == literal,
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
        let result = result_with("node_modules", Some(root.clone()));
        roots.record(Built {
            workdir: Path::new("/ws/app"),
            outputs: &["node_modules".to_string()],
            result: &result,
        });

        let found = roots.get(Path::new("/ws/app/./node_modules")).unwrap();
        assert_eq!(found.hash, root.hash);
        assert_eq!(found.size_bytes, root.size_bytes);
        assert!(roots.get(Path::new("/ws/app/other")).is_none());
    }

    #[test]
    fn an_entry_without_a_root_digest_clears_what_was_recorded_there() {
        let roots = OutputRoots::default();
        let outputs = ["dist".to_string()];
        let with = result_with("dist", Some(Digest::of_bytes(b"a")));
        roots.record(Built {
            workdir: Path::new("/ws"),
            outputs: &outputs,
            result: &with,
        });
        let without = result_with("dist", None);
        roots.record(Built {
            workdir: Path::new("/ws"),
            outputs: &outputs,
            result: &without,
        });
        assert!(roots.get(Path::new("/ws/dist")).is_none());
    }

    #[test]
    fn clones_share_one_record() {
        let roots = OutputRoots::default();
        let shared = roots.clone();
        let result = result_with("dist", Some(Digest::of_bytes(b"a")));
        roots.record(Built {
            workdir: Path::new("/ws"),
            outputs: &["dist".to_string()],
            result: &result,
        });
        assert!(shared.get(Path::new("/ws/dist")).is_some());
    }

    #[test]
    fn a_glob_remembers_the_directories_it_selected() {
        let roots = OutputRoots::default();
        let result = ActionResult {
            output_directories: ["a", "b"]
                .iter()
                .map(|member| OutputDirectory {
                    path: format!("packages/{member}/node_modules"),
                    tree_digest: Digest::of_bytes(member.as_bytes()),
                    root_directory_digest: Some(Digest::of_bytes(member.as_bytes())),
                })
                .collect(),
            ..ActionResult::default()
        };
        roots.record(Built {
            workdir: Path::new("/ws"),
            outputs: &["packages/*/node_modules".to_string()],
            result: &result,
        });

        let found = roots
            .declared(Path::new("/ws/packages/*/node_modules"))
            .unwrap();
        let paths: Vec<_> = found.iter().map(|built| built.path.clone()).collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("/ws/packages/a/node_modules"),
                PathBuf::from("/ws/packages/b/node_modules")
            ]
        );
    }

    #[test]
    fn a_pattern_that_also_selected_a_file_is_not_remembered() {
        let roots = OutputRoots::default();
        let mut result = result_with("dist/sub", Some(Digest::of_bytes(b"a")));
        result.output_files.push(cuenv_cas::OutputFile {
            path: "dist/app.js".to_string(),
            digest: Digest::of_bytes(b"js"),
            is_executable: false,
        });
        roots.record(Built {
            workdir: Path::new("/ws"),
            outputs: &["dist/*".to_string()],
            result: &result,
        });
        assert!(roots.declared(Path::new("/ws/dist/*")).is_none());
    }
}
