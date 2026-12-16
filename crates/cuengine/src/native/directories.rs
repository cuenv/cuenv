//! The directory walk of a recursive evaluation.
//!
//! It follows the rules of CUE's own `./...` walk, except that the walk root
//! itself is always loaded, whatever its name.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::module::{SkippedDirectory, SkippedReason};

/// What a recursive walk decided.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    /// Directories that hold a `.cue` file the loader reads, root first.
    pub(crate) directories: Vec<PathBuf>,
    /// Directories left out although they hold CUE files, sorted by path.
    pub(crate) skipped: Vec<SkippedDirectory>,
}

/// How a walk reports what it leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reporting {
    /// Leave directories out silently.
    Silent,
    /// List the left-out directories that hold CUE files.
    Listed,
}

/// One recursive directory walk.
pub(crate) struct DirectoryWalk<'walk> {
    /// The directory the walk starts at.
    pub(crate) root: &'walk Path,
    /// The module root that reported paths are relative to.
    pub(crate) module_root: &'walk Path,
    /// Whether left-out directories are reported.
    pub(crate) reporting: Reporting,
    /// Module-root-relative, slash-separated directories to leave out.
    pub(crate) excluded: &'walk BTreeSet<String>,
}

/// Normalises the excluded directories into a lookup set.
pub(crate) fn excluded_directories(directories: &[String]) -> BTreeSet<String> {
    directories
        .iter()
        .filter_map(|directory| {
            let cleaned = clean_slash_path(directory);
            (!cleaned.is_empty() && cleaned != ".").then_some(cleaned)
        })
        .collect()
}

/// Lexically cleans a slash-separated path like Go's `filepath.Clean`.
fn clean_slash_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let rooted = path.starts_with('/');
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_owned(),
        (false, false) => joined,
    }
}

/// Walks `walk.root`, listing the directories to load and the ones left out.
pub(crate) fn recursive_directories(walk: &DirectoryWalk<'_>) -> Walk {
    let mut result = Walk::default();
    visit(walk, walk.root, &mut result);
    result.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    result
}

fn visit(walk: &DirectoryWalk<'_>, directory: &Path, result: &mut Walk) {
    let is_root = directory == walk.root;
    if !is_root {
        let name = directory.file_name().unwrap_or_default();
        let reason = skipped_reason(directory, name).or_else(|| {
            walk.excluded
                .contains(&relative_slash_path(walk.module_root, directory))
                .then_some(SkippedReason::Excluded)
        });
        if let Some(reason) = reason {
            if walk.reporting == Reporting::Listed && contains_cue_file(directory) {
                result.skipped.push(SkippedDirectory {
                    path: relative_slash_path(walk.module_root, directory),
                    reason,
                });
            }
            return;
        }
    }
    let Ok(entries) = fs::read_dir(directory) else {
        // CUE ignores directories it cannot read; report them so a caller
        // that must see every instance can fail closed.
        if walk.reporting == Reporting::Listed && !is_root {
            result.skipped.push(SkippedDirectory {
                path: relative_slash_path(walk.module_root, directory),
                reason: SkippedReason::Unreadable,
            });
        }
        return;
    };
    let mut children = Vec::new();
    let mut loadable = false;
    for entry in entries.flatten() {
        let path = entry.path();
        // Like CUE's walk, a symbolic link to a directory is not followed.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            // The module directory of the walk root holds no packages.
            if is_root && entry.file_name() == "cue.mod" {
                continue;
            }
            children.push(path);
        } else if is_loadable_cue_file(&entry.file_name()) {
            loadable = true;
        }
    }
    if loadable {
        result.directories.push(directory.to_path_buf());
    }
    children.sort();
    for child in children {
        visit(walk, &child, result);
    }
}

/// Why CUE's walk leaves a (non-root) directory out.
fn skipped_reason(directory: &Path, name: &OsStr) -> Option<SkippedReason> {
    let name = name.to_string_lossy();
    if name.starts_with('.') {
        Some(SkippedReason::Dot)
    } else if name.starts_with('_') {
        Some(SkippedReason::Underscore)
    } else if name == "testdata" {
        Some(SkippedReason::Testdata)
    } else if directory.join("cue.mod").exists() {
        Some(SkippedReason::NestedModule)
    } else {
        None
    }
}

/// Whether a file name is a `.cue` file the loader reads: CUE ignores names
/// starting with `.` or `_`.
pub(crate) fn is_loadable_cue_file(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.ends_with(".cue") && !name.starts_with('.') && !name.starts_with('_')
}

/// Whether any regular file below `directory` has the `.cue` extension.
/// Unreadable subdirectories count as possibly holding one.
fn contains_cue_file(directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return true;
    };
    entries.flatten().any(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => contains_cue_file(&entry.path()),
        Ok(_) => entry.file_name().to_string_lossy().ends_with(".cue"),
        Err(_) => true,
    })
}

/// Names `directory` relative to `module_root` with forward slashes, falling
/// back to the absolute path outside the root and `.` for the root itself.
pub(crate) fn relative_slash_path(module_root: &Path, directory: &Path) -> String {
    match directory.strip_prefix(module_root) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => directory.to_string_lossy().replace('\\', "/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, relative: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, "package p\n").expect("write file");
    }

    #[test]
    fn cleans_exclusions_like_a_path() {
        let set = excluded_directories(&["a/./b/".to_owned(), ".".to_owned(), String::new()]);
        assert_eq!(set.into_iter().collect::<Vec<_>>(), ["a/b"]);
    }

    #[test]
    fn walk_follows_cue_rules_and_reports_skipped_trees() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        touch(root, "cue.mod/module.cue");
        touch(root, "env.cue");
        touch(root, "a/env.cue");
        touch(root, "a/b/deep.cue");
        touch(root, ".hidden/env.cue");
        touch(root, "_private/env.cue");
        touch(root, "testdata/env.cue");
        touch(root, "nested/cue.mod/module.cue");
        touch(root, "nested/env.cue");
        touch(root, "skipme/env.cue");
        touch(root, "empty/readme.md");
        let excluded = excluded_directories(&["skipme".to_owned()]);
        let walk = recursive_directories(&DirectoryWalk {
            root,
            module_root: root,
            reporting: Reporting::Listed,
            excluded: &excluded,
        });
        let loaded: Vec<String> = walk
            .directories
            .iter()
            .map(|d| relative_slash_path(root, d))
            .collect();
        assert_eq!(loaded, [".", "a", "a/b"]);
        let skipped: Vec<(String, SkippedReason)> = walk
            .skipped
            .iter()
            .map(|s| (s.path.clone(), s.reason))
            .collect();
        assert_eq!(
            skipped,
            [
                (".hidden".to_owned(), SkippedReason::Dot),
                ("_private".to_owned(), SkippedReason::Underscore),
                ("nested".to_owned(), SkippedReason::NestedModule),
                ("skipme".to_owned(), SkippedReason::Excluded),
                ("testdata".to_owned(), SkippedReason::Testdata),
            ]
        );
    }
}
