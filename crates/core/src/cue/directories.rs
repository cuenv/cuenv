//! Recursive directory discovery matching CUE's `./...` traversal rules.

use super::paths::{clean_slash_path, relative_slash_path};
use super::types::{SkippedDirectories, SkippedDirectory, SkippedReason};
use rustc_hash::FxHashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Input for a recursive directory walk.
pub struct DirectoryWalk<'walk> {
    /// Root directory where the walk begins (always visited even if dot/underscore-named).
    pub root: &'walk Path,
    /// Module root used to compute relative paths in `SkippedDirectory` and exclusions.
    pub module_root: &'walk Path,
    /// Whether left-out directories holding `.cue` files are reported.
    pub skipped_policy: SkippedDirectories,
    /// Normalized module-root-relative excluded directory paths.
    pub excluded: FxHashSet<String>,
}

/// Result of a recursive directory walk.
pub struct WalkResult {
    /// Directories holding at least one loadable `.cue` file.
    pub directories: Vec<PathBuf>,
    /// Left-out directories holding `.cue` files (sorted by path).
    pub skipped: Vec<SkippedDirectory>,
}

/// Build the normalized lookup set for [`super::ModuleEvalOptions::exclude_directories`].
#[must_use]
pub fn excluded_directories(directories: &[String]) -> FxHashSet<String> {
    let mut set = FxHashSet::default();
    for dir in directories {
        let cleaned = clean_slash_path(dir);
        if cleaned != "." && !cleaned.is_empty() {
            set.insert(cleaned);
        }
    }
    set
}

/// Walk `walk.root` recursively following CUE's `./...` rules.
#[must_use]
pub fn recursive_directories(walk: &DirectoryWalk<'_>) -> WalkResult {
    let mut state = WalkState {
        walk,
        module_dir: walk.root.join("cue.mod"),
        directories: Vec::new(),
        skipped: Vec::new(),
    };
    state.visit(walk.root);
    state.directories.sort();
    state
        .skipped
        .sort_by(|left, right| left.path.cmp(&right.path));
    WalkResult {
        directories: state.directories,
        skipped: state.skipped,
    }
}

struct WalkState<'walk> {
    walk: &'walk DirectoryWalk<'walk>,
    module_dir: PathBuf,
    directories: Vec<PathBuf>,
    skipped: Vec<SkippedDirectory>,
}

impl WalkState<'_> {
    fn visit(&mut self, current: &Path) {
        let Ok(entries) = fs::read_dir(current) else {
            if current == self.walk.root {
                self.directories.push(current.to_path_buf());
            } else if self.walk.skipped_policy == SkippedDirectories::Report {
                self.skipped.push(SkippedDirectory {
                    path: relative_slash_path(self.walk.module_root, current),
                    reason: SkippedReason::Unreadable,
                });
            }
            return;
        };

        let mut has_loadable_cue = false;
        let mut child_dirs = Vec::new();

        for entry_result in entries {
            let Ok(entry) = entry_result else {
                continue;
            };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            if file_type.is_dir() {
                if path == self.module_dir {
                    continue;
                }
                let reason = skipped_reason(&path, &name_str).or_else(|| {
                    let rel = relative_slash_path(self.walk.module_root, &path);
                    self.walk
                        .excluded
                        .contains(&rel)
                        .then_some(SkippedReason::Excluded)
                });
                if let Some(reason) = reason {
                    if self.walk.skipped_policy == SkippedDirectories::Report
                        && contains_cue_file(&path)
                    {
                        self.skipped.push(SkippedDirectory {
                            path: relative_slash_path(self.walk.module_root, &path),
                            reason,
                        });
                    }
                    continue;
                }
                child_dirs.push(path);
            } else if is_loadable_cue_filename(&name_str) {
                has_loadable_cue = true;
            }
        }

        if has_loadable_cue {
            self.directories.push(current.to_path_buf());
        }

        child_dirs.sort();
        for child in child_dirs {
            self.visit(&child);
        }
    }
}

/// Whether a filename directly inside a directory is a loadable CUE file.
#[must_use]
pub fn is_loadable_cue_filename(name: &str) -> bool {
    if name.starts_with('.') || name.starts_with('_') {
        return false;
    }
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
}

fn skipped_reason(path: &Path, name: &str) -> Option<SkippedReason> {
    if name.starts_with('.') {
        return Some(SkippedReason::Dot);
    }
    if name.starts_with('_') {
        return Some(SkippedReason::Underscore);
    }
    if name == "testdata" {
        return Some(SkippedReason::Testdata);
    }
    if path.join("cue.mod").exists() {
        return Some(SkippedReason::NestedModule);
    }
    None
}

fn contains_cue_file(directory: &Path) -> bool {
    for entry in walkdir::WalkDir::new(directory) {
        let Ok(entry) = entry else {
            // Unreadable subdirectories count as possibly holding a CUE file.
            return true;
        };
        if !entry.file_type().is_dir()
            && entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
        {
            return true;
        }
    }
    false
}
