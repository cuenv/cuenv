//! Version control access used when publishing modules.

use std::ffi::OsStr;
use std::num::IntErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, FixedOffset, Local};
use rscue_core::vfs::FileMetadata;
use rscue_core::{FileSystem, VfsErrorKind};

use crate::import_path::{clean_path, relative_path, resolve_path};
use crate::modfile::SourceKind;
use crate::modload_error::{format_path_error, format_vfs_path_error};
use crate::module::go_quote;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
/// The vcs error type.
pub struct VcsError(pub String);

/// Operations on a repository that can supply a module for publication.
pub trait Vcs {
    /// Returns the root.
    fn root(&self) -> &Path;

    /// Lists tracked files in lexical order, relative to `dir`. An empty `dir`
    /// means the repository root, and a relative `dir` is resolved from the root.
    ///
    /// # Errors
    ///
    /// Returns an error if list files fails.
    fn list_files(&self, dir: &Path, paths: &[&Path]) -> Result<Vec<PathBuf>, VcsError>;

    /// Reports the repository status, optionally checking only the given pathspecs.
    ///
    /// # Errors
    ///
    /// Returns an error if status fails.
    fn status(&self, paths: &[&Path]) -> Result<VcsStatus, VcsError>;
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
/// The vcs status type.
pub struct VcsStatus {
    /// The revision.
    pub revision: String,
    /// The commit time.
    pub commit_time: Option<DateTime<FixedOffset>>,
    /// The uncommitted.
    pub uncommitted: bool,
}

#[derive(Debug)]
/// The git vcs type.
pub struct GitVcs {
    root: PathBuf,
}

impl Vcs for GitVcs {
    fn root(&self) -> &Path {
        &self.root
    }

    fn list_files(&self, dir: &Path, paths: &[&Path]) -> Result<Vec<PathBuf>, VcsError> {
        let resolved;
        let dir = if dir.is_absolute() {
            dir
        } else if dir.as_os_str().is_empty() {
            self.root()
        } else {
            resolved = resolve_path(self.root(), dir);
            &resolved
        };
        let output = git(dir, &["ls-files", "-z", "--"], paths)?;
        let output = output.strip_suffix(b"\0").unwrap_or(&output);
        if output.is_empty() {
            return Ok(Vec::new());
        }
        let mut files: Vec<_> = output.split(|&byte| byte == 0).collect();
        files.sort_unstable();
        Ok(files.into_iter().map(git_path).collect())
    }

    fn status(&self, paths: &[&Path]) -> Result<VcsStatus, VcsError> {
        let changes = git(self.root(), &["status", "--porcelain", "--"], paths)?;
        let uncommitted = !changes.is_empty();
        let head = match git(
            self.root(),
            &[
                "-c",
                "log.showsignature=false",
                "log",
                "-1",
                "--format=%H:%ct",
            ],
            &[],
        ) {
            Ok(head) => head,
            // An uncommitted working tree may belong to an empty repository.
            Err(_) if uncommitted => {
                return Ok(VcsStatus {
                    uncommitted,
                    ..VcsStatus::default()
                });
            }
            Err(error) => return Err(error),
        };
        let (revision, commit_time) = parse_revision_time(&String::from_utf8_lossy(&head))?;
        Ok(VcsStatus {
            revision,
            commit_time: Some(commit_time),
            uncommitted,
        })
    }
}

fn git_path(path: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(path).into()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(path).as_ref().into()
    }
}

/// Finds the repository whose working tree contains `dir`.
///
/// # Errors
///
/// Returns an error if new fails.
pub fn new(
    fs: &(impl FileSystem + ?Sized),
    kind: SourceKind,
    dir: &Path,
) -> Result<GitVcs, VcsError> {
    if kind != SourceKind::Git {
        return Err(VcsError(format!(
            "unrecognized VCS type {}",
            go_quote(kind.as_str(), '"')
        )));
    }

    let cleaned = clean_path(dir);
    let root = cleaned.ancestors().find(|dir| fs.exists(&dir.join(".git")));
    match root {
        Some(root) => Ok(GitVcs {
            root: if root.as_os_str().is_empty() {
                Path::new(".")
            } else {
                root
            }
            .into(),
        }),
        None => Err(VcsError(format!(
            "git VCS not found in any parent of {}",
            go_quote(&dir.to_string_lossy(), '"')
        ))),
    }
}

/// Finds a clean, regular `LICENSE` file at the repository root, if present.
/// `working_dir` is the base for paths used in diagnostics.
///
/// # Errors
///
/// Returns an error if root license file fails.
pub fn root_license_file(
    fs: &(impl FileSystem + ?Sized),
    vcs: &(impl Vcs + ?Sized),
    working_dir: &Path,
) -> Result<Option<PathBuf>, VcsError> {
    let license = vcs.root().join("LICENSE");
    let display_path =
        || relative_path(&clean_path(working_dir), &license).unwrap_or_else(|| license.clone());

    match fs.symlink_metadata(&license) {
        Ok(FileMetadata::File { .. }) => {}
        Ok(_) => {
            return Err(VcsError(format!(
                "{} is not a regular file",
                display_path().display()
            )));
        }
        Err(error) if error.kind == VfsErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(VcsError(format_vfs_path_error(
                "lstat",
                &license.to_string_lossy(),
                &error,
            )));
        }
    }
    if vcs.status(&[&license])?.uncommitted {
        return Err(VcsError(format!(
            "VCS state is not clean for {}",
            display_path().display()
        )));
    }
    Ok(Some(license))
}

fn parse_revision_time(output: &str) -> Result<(String, DateTime<FixedOffset>), VcsError> {
    let trimmed = output.trim();
    let (revision, timestamp) = trimmed.split_once(':').unwrap_or((trimmed, ""));
    if revision.is_empty() {
        return Err(VcsError(format!(
            "unrecognized VCS tool output {}",
            go_quote(output, '"')
        )));
    }
    let seconds: i64 = timestamp
        .parse()
        .map_err(|error: std::num::ParseIntError| {
            let reason = match error.kind() {
                IntErrorKind::PosOverflow | IntErrorKind::NegOverflow => "value out of range",
                _ => "invalid syntax",
            };
            VcsError(format!(
                "unrecognized VCS tool output: strconv.ParseInt: parsing {}: {reason}",
                go_quote(timestamp, '"')
            ))
        })?;
    let time = DateTime::from_timestamp(seconds, 0).ok_or_else(|| {
        VcsError(format!(
            "unrecognized VCS tool output {}",
            go_quote(output, '"')
        ))
    })?;
    Ok((
        revision.to_owned(),
        time.with_timezone(&Local).fixed_offset(),
    ))
}

fn git(dir: &Path, args: &[&str], paths: &[&Path]) -> Result<Vec<u8>, VcsError> {
    let args = args
        .iter()
        .map(OsStr::new)
        .chain(paths.iter().map(|path| path.as_os_str()));
    let command = || {
        let arguments = args
            .clone()
            .map(|arg| go_quote(&arg.to_string_lossy(), '"'))
            .collect::<Vec<_>>();
        format!("running \"git\" [{}]", arguments.join(" "))
    };
    let output = Command::new("git")
        .args(args.clone())
        .current_dir(dir)
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                let message = if dir.is_dir() {
                    "exec: \"git\": executable file not found in $PATH".to_owned()
                } else {
                    format_path_error("chdir", &dir.to_string_lossy(), &error)
                };
                VcsError(format!("{}: {message}", command()))
            } else {
                VcsError(format!("{}: {error}", command()))
            }
        })?;
    if !output.status.success() {
        let status = output.status.code().map_or_else(
            || output.status.to_string(),
            |code| format!("exit status {code}"),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VcsError(format!(
            "{}: {status}: {}",
            command(),
            stderr.trim()
        )));
    }
    Ok(output.stdout)
}
