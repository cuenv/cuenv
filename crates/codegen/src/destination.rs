//! Where a generated file may be written.
//!
//! A generated path is data from the project's CUE, so it is never trusted to
//! stay inside the project: it must be relative, must not climb out with `..`,
//! and must not reach the project's own `.git`. Nothing already on the way may
//! be a symbolic link either, because writing through one lands wherever it
//! points.

use cuenv_core::{Error, Result};
use std::path::{Component, Path, PathBuf};

/// A validated destination inside the project.
#[derive(Debug, Clone)]
pub struct Destination {
    /// The path below the project root, normalized.
    pub relative: PathBuf,
    /// The path on disk.
    pub path: PathBuf,
}

/// Resolves `relative` below `project_root`, or says why it may not be written.
pub fn resolve(project_root: &Path, relative: &str) -> Result<Destination> {
    let refuse = |reason: &str| {
        Error::configuration(format!(
            "Refusing to generate '{relative}': {reason}. Generated paths must be relative to the project and stay inside it."
        ))
    };
    if relative.trim().is_empty() {
        return Err(refuse("the path is empty"));
    }
    let mut normalized = PathBuf::new();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(name) => {
                if name == ".git" {
                    return Err(refuse("it is inside .git"));
                }
                normalized.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(refuse("it climbs out of the project with '..'")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(refuse("it is an absolute path"));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(refuse("it names the project directory itself"));
    }

    let mut walked = project_root.to_path_buf();
    for part in &normalized {
        walked.push(part);
        match std::fs::symlink_metadata(&walked) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(refuse(&format!(
                    "'{}' is a symbolic link, and a write would follow it",
                    walked
                        .strip_prefix(project_root)
                        .unwrap_or(&walked)
                        .display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(Error::io_with_path(
                    "inspect generated path",
                    walked.clone(),
                    e,
                ));
            }
        }
    }

    Ok(Destination {
        path: project_root.join(&normalized),
        relative: normalized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_relative_path_resolves_below_the_project() {
        let root = tempfile::tempdir().expect("tempdir");
        let destination = resolve(root.path(), "./src/../x").expect_err("climbs");
        assert!(destination.to_string().contains("'..'"));

        let destination = resolve(root.path(), "./src/out.txt").expect("resolves");
        assert_eq!(destination.relative, Path::new("src/out.txt"));
        assert_eq!(destination.path, root.path().join("src/out.txt"));
    }

    #[test]
    fn paths_outside_the_project_are_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        for bad in [
            "",
            "  ",
            ".",
            "/etc/passwd",
            "../x",
            "a/../../x",
            ".git/hooks/pre-commit",
            "a/.git/config",
        ] {
            assert!(
                resolve(root.path(), bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_on_the_way_is_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir");
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).expect("symlink");
        std::fs::write(outside.path().join("file"), "x").expect("file");
        std::os::unix::fs::symlink(outside.path().join("file"), root.path().join("leaf"))
            .expect("symlink");

        assert!(resolve(root.path(), "link/out.txt").is_err());
        assert!(resolve(root.path(), "leaf").is_err());
        assert!(resolve(root.path(), "fresh/out.txt").is_ok());
    }
}
