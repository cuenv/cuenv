//! Publishing a set of generated files as one unit.
//!
//! Every file is written beside its destination first. Only when all of them
//! are written are they renamed into place, and a rename that fails puts the
//! files already replaced back as they were, so a failure never leaves a mix
//! of old and new content.

use cuenv_core::{Error, Result};
use std::path::{Path, PathBuf};

/// A file to publish.
#[derive(Debug)]
pub struct Publication<'file> {
    /// Where the file goes.
    pub path: &'file Path,
    /// The project-relative name, for messages.
    pub label: &'file str,
    /// What it holds afterwards.
    pub content: &'file str,
}

enum Before {
    Absent,
    Bytes(Vec<u8>),
}

/// What publishing changed, so it can be undone.
#[derive(Default)]
#[must_use]
pub struct Published {
    replaced: Vec<(PathBuf, Before)>,
    created_directories: Vec<PathBuf>,
}

impl Published {
    /// Puts every published file back as it was and removes the directories
    /// publishing created.
    pub fn roll_back(self) {
        for (path, before) in self.replaced.into_iter().rev() {
            let restored = match before {
                Before::Absent => std::fs::remove_file(&path),
                Before::Bytes(bytes) => std::fs::write(&path, bytes),
            };
            if let Err(error) = restored {
                tracing::error!(path = %path.display(), %error, "could not restore a generated file");
            }
        }
        for directory in self.created_directories.into_iter().rev() {
            // Only the empty ones: anything else is not ours.
            let _ = std::fs::remove_dir(&directory);
        }
    }
}

fn temporary_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.cuenv-{}.tmp", std::process::id()))
}

fn create_directories(parent: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut cursor = Some(parent);
    while let Some(directory) = cursor {
        if directory.as_os_str().is_empty() || directory.exists() {
            break;
        }
        missing.push(directory.to_path_buf());
        cursor = directory.parent();
    }
    for directory in missing.into_iter().rev() {
        std::fs::create_dir(&directory)?;
        created.push(directory);
    }
    Ok(())
}

/// Publishes `files` together.
///
/// # Errors
///
/// Returns the first failure after undoing everything published so far.
pub fn publish(files: &[Publication<'_>]) -> Result<Published> {
    let mut published = Published::default();
    let mut staged: Vec<(PathBuf, usize)> = Vec::new();

    let stage = |published: &mut Published, staged: &mut Vec<(PathBuf, usize)>| {
        for (index, file) in files.iter().enumerate() {
            if let Some(parent) = file.path.parent() {
                create_directories(parent, &mut published.created_directories).map_err(|e| {
                    Error::io_with_path(
                        format!("create parent directory for {}", file.label),
                        parent.to_path_buf(),
                        e,
                    )
                })?;
            }
            let temporary = temporary_for(file.path);
            std::fs::write(&temporary, file.content).map_err(|e| {
                Error::io_with_path(format!("write {}", file.label), temporary.clone(), e)
            })?;
            staged.push((temporary.clone(), index));
            if let Ok(metadata) = std::fs::metadata(file.path) {
                // A replaced file keeps its permissions.
                let _ = std::fs::set_permissions(&temporary, metadata.permissions());
            }
        }
        Ok::<(), Error>(())
    };
    if let Err(error) = stage(&mut published, &mut staged) {
        for (temporary, _) in &staged {
            let _ = std::fs::remove_file(temporary);
        }
        published.roll_back();
        return Err(error);
    }

    let mut remaining = staged.into_iter();
    while let Some((temporary, index)) = remaining.next() {
        let file = &files[index];
        let before = match std::fs::read(file.path) {
            Ok(bytes) => Before::Bytes(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Before::Absent,
            Err(e) => {
                let _ = std::fs::remove_file(&temporary);
                for (rest, _) in remaining {
                    let _ = std::fs::remove_file(rest);
                }
                published.roll_back();
                return Err(Error::io_with_path(
                    format!("read {}", file.label),
                    file.path.to_path_buf(),
                    e,
                ));
            }
        };
        if let Err(e) = std::fs::rename(&temporary, file.path) {
            let _ = std::fs::remove_file(&temporary);
            for (rest, _) in remaining {
                let _ = std::fs::remove_file(rest);
            }
            published.roll_back();
            return Err(Error::io_with_path(
                format!("write {}", file.label),
                file.path.to_path_buf(),
                e,
            ));
        }
        published.replaced.push((file.path.to_path_buf(), before));
    }
    Ok(published)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_files_are_published_and_no_temporary_is_left() {
        let root = tempfile::tempdir().expect("tempdir");
        let a = root.path().join("a/one.txt");
        let b = root.path().join("two.txt");
        std::fs::write(&b, "old").expect("seed");

        let published = publish(&[
            Publication {
                path: &a,
                label: "a/one.txt",
                content: "1",
            },
            Publication {
                path: &b,
                label: "two.txt",
                content: "2",
            },
        ])
        .expect("publish");

        assert_eq!(std::fs::read_to_string(&a).expect("a"), "1");
        assert_eq!(std::fs::read_to_string(&b).expect("b"), "2");
        let leftovers: Vec<_> = std::fs::read_dir(root.path())
            .expect("dir")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        drop(published);
    }

    #[test]
    fn a_failure_restores_what_was_replaced_and_removes_what_was_created() {
        let root = tempfile::tempdir().expect("tempdir");
        let first = root.path().join("new/first.txt");
        let second = root.path().join("second.txt");
        // The second destination is a non-empty directory: the rename fails
        // after the first file is already in place.
        std::fs::create_dir_all(second.join("inner")).expect("blocking directory");
        let third = root.path().join("third.txt");
        std::fs::write(&third, "kept").expect("seed");

        let error = publish(&[
            Publication {
                path: &first,
                label: "new/first.txt",
                content: "1",
            },
            Publication {
                path: &second,
                label: "second.txt",
                content: "2",
            },
            Publication {
                path: &third,
                label: "third.txt",
                content: "3",
            },
        ])
        .err()
        .expect("must fail");

        assert!(error.to_string().contains("second.txt"), "{error}");
        assert!(
            !first.exists(),
            "a file created by the failed run is removed"
        );
        assert!(
            !root.path().join("new").exists(),
            "so is the directory made for it"
        );
        assert_eq!(std::fs::read_to_string(&third).expect("third"), "kept");
    }

    #[test]
    fn a_failure_in_the_middle_restores_the_prior_bytes() {
        let root = tempfile::tempdir().expect("tempdir");
        let first = root.path().join("first.txt");
        std::fs::write(&first, "old").expect("seed");
        let blocked = root.path().join("blocked");
        std::fs::create_dir_all(blocked.join("inner")).expect("blocking directory");

        let result = publish(&[
            Publication {
                path: &first,
                label: "first.txt",
                content: "new",
            },
            Publication {
                path: &blocked,
                label: "blocked",
                content: "x",
            },
        ]);

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&first).expect("first"), "old");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        let script = root.path().join("run.sh");
        std::fs::write(&script, "old").expect("seed");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).expect("mode");

        let _ = publish(&[Publication {
            path: &script,
            label: "run.sh",
            content: "new",
        }])
        .expect("publish");

        let mode = std::fs::metadata(&script)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o750);
    }
}
