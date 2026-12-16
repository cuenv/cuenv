// Copyright 2019 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license in flate/LICENSE.
// Ported from cuelang.org/go v0.18.0 mod/modzip.

//! Archive creation and source checks for CUE modules.

use std::fmt;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use rscue_core::vfs::FileMetadata;
use rscue_core::{FileSystem, VfsError, VfsErrorKind};
use rustc_hash::FxHashSet;

use crate::cache::{CollisionChecker, IsDir};
use crate::import_path::clean_path;
use crate::modfile::{LOCAL_MODULE_FILE, MODULE_FILE};
use crate::module::{check_file_path, go_quote};

#[doc(hidden)]
pub mod flate;
mod zip;

/// Maximum total uncompressed module source size.
pub const MAX_ZIP_FILE: u64 = 500 << 20;
/// Maximum size of `cue.mod/module.cue`.
pub const MAX_CUE_MOD: u64 = 16 << 20;
/// Maximum size of the root `LICENSE`.
pub const MAX_LICENSE: u64 = 16 << 20;

const VENDORED: &str = "file is in vendor directory";
const NOT_REGULAR: &str = "not a regular file";
const LOCAL_MODULE_OMITTED: &str = "cue.mod/local-module.cue holds development-time configuration and is never part of a published module";

/// A slash-separated archive path and its source in the supplied filesystem.
#[derive(Clone, Copy, Debug)]
pub struct File<'a> {
    /// The path.
    pub path: &'a str,
    /// The source.
    pub source: &'a Path,
}

/// Reason a file was omitted or rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError {
    /// The path.
    pub path: String,
    /// The reason.
    pub reason: String,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

/// File selection and validation report. Directory checks use filesystem paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckedFiles {
    /// The valid.
    pub valid: Vec<String>,
    /// The omitted.
    pub omitted: Vec<FileError>,
    /// The invalid.
    pub invalid: Vec<FileError>,
    /// The size error.
    pub size_error: Option<String>,
    /// The no mod error.
    pub no_mod_error: Option<String>,
}

impl CheckedFiles {
    /// Returns the error in the same order of precedence as Go's CheckedFiles.Err.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.size_error.clone().or_else(|| {
            if self.invalid.is_empty() {
                self.no_mod_error.clone()
            } else {
                Some(
                    self.invalid
                        .iter()
                        .map(FileError::to_string)
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        })
    }
}

/// Error walking a directory or creating a module zip.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

/// Checks a list of files without opening them. The report preserves input order.
pub fn check_files(fs: &impl FileSystem, files: &[File<'_>]) -> CheckedFiles {
    check(fs, files).0
}

/// Checks the files selected by a directory walk without opening file contents.
///
/// # Errors
///
/// Returns an error if check dir fails.
pub fn check_dir(fs: &impl FileSystem, root: &Path) -> Result<CheckedFiles, Error> {
    let tree = list_files(fs, root).map_err(Error)?;
    let mut checked = check_files(fs, &tree.files());
    checked.omitted.extend(tree.omitted);
    let full_path = |p: &str| clean_path(&root.join(p)).to_string_lossy().into_owned();
    for path in &mut checked.valid {
        *path = full_path(path);
    }
    for issue in checked.omitted.iter_mut().chain(&mut checked.invalid) {
        issue.path = full_path(&issue.path);
    }
    Ok(checked)
}

/// Writes a module zip with entries sorted by path depth, then lexically.
///
/// Go's Create takes a module version but does not inspect it. Callers can use
/// [`crate::module::Version`] when validating the module being published.
///
/// # Errors
///
/// Returns an error if create fails.
pub fn create(writer: impl Write, fs: &impl FileSystem, files: &[File<'_>]) -> Result<(), Error> {
    create_sorted(writer, fs, files.to_vec()).map_err(|err| zip_error("create zip", "", err))
}

/// Writes a module zip from a directory, skipping VCS directories and nested modules.
///
/// # Errors
///
/// Returns an error if create from dir fails.
pub fn create_from_dir(writer: impl Write, fs: &impl FileSystem, root: &Path) -> Result<(), Error> {
    let dir = root.to_string_lossy();
    let tree =
        list_files(fs, root).map_err(|err| zip_error("create zip from directory", &dir, err))?;
    create_sorted(writer, fs, tree.files()).map_err(|err| zip_error("create zip", &dir, err))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn zip_error(verb: &str, path: &str, err: String) -> Error {
    if path.is_empty() {
        Error(format!("{verb}: {err}"))
    } else {
        Error(format!("{verb} {path}: {err}"))
    }
}

fn create_sorted(
    writer: impl Write,
    fs: &impl FileSystem,
    mut files: Vec<File<'_>>,
) -> Result<(), String> {
    files.sort_by_cached_key(|file| (file.path.bytes().filter(|&b| b == b'/').count(), file.path));
    let (checked, valid) = check(fs, &files);
    if let Some(err) = checked.error() {
        return Err(err);
    }

    let mut output = BufWriter::with_capacity(4096, writer);
    let result = (|| {
        let mut zip = zip::ZipWriter::new(&mut output);
        for (file, size) in valid {
            let data = fs
                .read_bytes_limited(file.source, usize::try_from(size).unwrap_or(usize::MAX) + 1)
                .map_err(|err| fs_error("open", &err))?;
            if data.len() as u64 > size {
                return Err(format!(
                    "file {} is larger than declared size",
                    go_quote(file.path, '"')
                ));
            }
            zip.add(file.path, &data).map_err(|err| err.to_string())?;
        }
        zip.finish().map_err(|err| err.to_string())
    })();
    if result.is_err() {
        // Go only flushes the pending archive buffer on a successful Close.
        let _ = output.into_parts();
        return result;
    }
    output.into_inner().map(|_| ()).map_err(|err| {
        let (err, output) = err.into_parts();
        let _ = output.into_parts();
        err.to_string()
    })
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn check<'a>(fs: &impl FileSystem, files: &[File<'a>]) -> (CheckedFiles, Vec<(File<'a>, u64)>) {
    let mut checked = CheckedFiles::default();
    let mut valid = Vec::new();
    let mut error_paths = FxHashSet::default();
    let mut collisions = CollisionChecker::default();
    let mut remaining = MAX_ZIP_FILE;
    let mut found_module = false;
    let module_dirs: FxHashSet<_> = files
        .iter()
        .filter_map(|file| module_dir(file.path))
        .collect();
    for &file in files {
        let p = file.path;
        let result = inspect_file(InspectFileArgs {
            fs,
            file,
            module_dirs: &module_dirs,
            collisions: &mut collisions,
        })
        .and_then(|size| {
            let Some(size) = size else { return Ok(None) };
            if let Some(next) = remaining.checked_sub(size) {
                remaining = next;
            } else if checked.size_error.is_none() {
                checked.size_error = Some(format!(
                    "module source tree too large (max size is {MAX_ZIP_FILE} bytes)"
                ));
            }
            check_special_size(p, size).map_err(Rejected::Invalid)?;
            found_module |= p == MODULE_FILE;
            Ok(Some(size))
        });
        match result {
            Ok(Some(size)) => {
                checked.valid.push(p.to_owned());
                valid.push((file, size));
            }
            Ok(None) => {}
            Err(reason) if error_paths.insert(p) => {
                let (list, reason) = match reason {
                    Rejected::Invalid(err) => (&mut checked.invalid, err),
                    Rejected::Omitted(err) => (&mut checked.omitted, err.to_owned()),
                };
                list.push(FileError {
                    path: p.to_owned(),
                    reason,
                });
            }
            Err(_) => {}
        }
    }
    if !found_module {
        checked.no_mod_error = Some("no cue.mod/module.cue file found".to_owned());
    }
    (checked, valid)
}

enum Rejected {
    Invalid(String),
    Omitted(&'static str),
}

impl From<&str> for Rejected {
    fn from(reason: &str) -> Self {
        Self::Invalid(reason.to_owned())
    }
}

struct InspectFileArgs<'a0, 'a1, 'a2, 'a3, 'a4, Impl0: FileSystem> {
    fs: &'a0 Impl0,
    file: File<'a1>,
    module_dirs: &'a2 FxHashSet<&'a3 str>,
    collisions: &'a4 mut CollisionChecker,
}

fn inspect_file(
    InspectFileArgs {
        fs,
        file,
        module_dirs,
        collisions,
    }: InspectFileArgs<'_, '_, '_, '_, '_, impl FileSystem>,
) -> Result<Option<u64>, Rejected> {
    let path = file.path;
    let metadata = fs
        .symlink_metadata(file.source)
        .map_err(|err| Rejected::Invalid(fs_error("lstat", &err)))?;
    if metadata == FileMetadata::Directory {
        return Ok(None);
    }
    check_clean_path(path)?;
    if path.starts_with('/') {
        return Err("file path is not relative".into());
    }
    if is_vendored(path) {
        return Err(Rejected::Omitted(VENDORED));
    }
    if path
        .match_indices('/')
        .rev()
        .any(|(i, _)| module_dirs.contains(&path[..i]))
    {
        return Err(Rejected::Omitted("file is in another module"));
    }
    match path {
        ".hg_archival.txt" => {
            return Err(Rejected::Omitted(
                "file is inserted by 'hg archive' and is always omitted",
            ));
        }
        LOCAL_MODULE_FILE => {
            return Err(Rejected::Omitted(LOCAL_MODULE_OMITTED));
        }
        _ => {}
    }
    check_file_path(path).map_err(|err| Rejected::Invalid(err.to_string()))?;
    check_cue_mod_case(path)?;
    collisions
        .check(path, IsDir::No)
        .map_err(Rejected::Invalid)?;
    match metadata {
        FileMetadata::File { len } => Ok(Some(len)),
        FileMetadata::Symlink => Err(Rejected::Omitted("file is a symbolic link")),
        _ => Err(Rejected::Omitted(NOT_REGULAR)),
    }
}

pub(crate) fn check_zip_path(
    path: &str,
    is_dir: IsDir,
    collisions: &mut CollisionChecker,
) -> Result<(), String> {
    let is_dir = matches!(is_dir, IsDir::Yes);
    check_clean_path(path).map_err(str::to_owned)?;
    check_file_path(path).map_err(|error| error.to_string())?;
    if path == LOCAL_MODULE_FILE {
        return Err(LOCAL_MODULE_OMITTED.to_owned());
    }
    collisions.check(path, if is_dir { IsDir::Yes } else { IsDir::No })?;
    if let Some(parent) = module_dir(path) {
        if !parent.is_empty() {
            return Err("cue.mod not in module root directory".to_owned());
        }
        if !path.contains('/') {
            return Err("cue.mod is not a directory".to_owned());
        }
        check_cue_mod_case(path).map_err(str::to_owned)?;
    }
    Ok(())
}

fn check_cue_mod_case(path: &str) -> Result<(), &'static str> {
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    if top.eq_ignore_ascii_case("cue.mod") {
        if top != "cue.mod" {
            return Err("cue.mod directories must have lowercase names");
        }
        if rest.eq_ignore_ascii_case("module.cue") && rest != "module.cue" {
            return Err("cue.mod/module.cue files must have lowercase names");
        }
    }
    Ok(())
}

pub(crate) fn check_special_size(path: &str, size: u64) -> Result<(), String> {
    let limit = match path {
        MODULE_FILE => MAX_CUE_MOD,
        "LICENSE" => MAX_LICENSE,
        _ => return Ok(()),
    };
    if size > limit {
        return Err(format!("{path} file too large (max size is {limit} bytes)"));
    }
    Ok(())
}

fn check_clean_path(path: &str) -> Result<(), &'static str> {
    if matches!(path, "/" | ".") {
        return Ok(());
    }
    let relative = !path.starts_with('/');
    let mut leading_parents = relative;
    let clean = path
        .strip_prefix('/')
        .unwrap_or(path)
        .split('/')
        .all(|part| match part {
            "" | "." => false,
            ".." => leading_parents,
            _ => {
                leading_parents = false;
                true
            }
        });
    clean.then_some(()).ok_or("file path is not clean")
}

fn is_vendored(path: &str) -> bool {
    path.starts_with("cue.mod/vendor/")
}

/// Go uses the last case-insensitive cue.mod component, even for nested cue.mod paths.
fn module_dir(path: &str) -> Option<&str> {
    let mut remaining = path;
    loop {
        let (parent, name) = remaining.rsplit_once('/').unwrap_or(("", remaining));
        if name.eq_ignore_ascii_case("cue.mod") {
            return Some(parent);
        }
        remaining = parent.trim_end_matches('/');
        if remaining.is_empty() {
            return None;
        }
    }
}

struct FileTree {
    valid: Vec<(String, PathBuf)>,
    omitted: Vec<FileError>,
}

impl FileTree {
    fn files(&self) -> Vec<File<'_>> {
        self.valid
            .iter()
            .map(|(path, source)| File { path, source })
            .collect()
    }

    fn omit(&mut self, path: String, reason: &'static str) {
        self.omitted.push(FileError {
            path,
            reason: reason.to_owned(),
        });
    }
}

fn list_files(fs: &impl FileSystem, root: &Path) -> Result<FileTree, String> {
    let mut tree = FileTree {
        valid: Vec::new(),
        omitted: Vec::new(),
    };
    let meta = fs
        .symlink_metadata(root)
        .map_err(|err| fs_error("lstat", &err))?;
    match meta {
        FileMetadata::Directory => visit_dir(VisitDirArgs {
            fs,
            dir: root,
            prefix: "",
            tree: &mut tree,
        })?,
        FileMetadata::File { .. } => tree.valid.push((".".to_owned(), root.to_owned())),
        _ => tree.omit(".".to_owned(), NOT_REGULAR),
    }
    Ok(tree)
}

struct VisitDirArgs<'a0, 'a1, 'a2, 'a3, Impl0: FileSystem> {
    fs: &'a0 Impl0,
    dir: &'a1 Path,
    prefix: &'a2 str,
    tree: &'a3 mut FileTree,
}

fn visit_dir(
    VisitDirArgs {
        fs,
        dir,
        prefix,
        tree,
    }: VisitDirArgs<'_, '_, '_, '_, impl FileSystem>,
) -> Result<(), String> {
    let mut entries = fs.read_dir(dir).map_err(|err| fs_error("open", &err))?;
    entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    for entry in entries {
        let name = &entry.file_name;
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let source = clean_path(&dir.join(name));
        if is_vendored(&path) {
            tree.omit(path.clone(), VENDORED);
            // Go's walk still descends into these directories, reporting every entry.
            if entry.is_dir {
                visit_dir(VisitDirArgs {
                    fs,
                    dir: &source,
                    prefix: &path,
                    tree,
                })?;
            }
        } else if entry.is_dir {
            if matches!(name.as_str(), ".bzr" | ".git" | ".hg" | ".svn") {
                tree.omit(path, "directory is a version control repository");
            } else if fs.symlink_metadata(&source.join("cue.mod")).is_ok() {
                tree.omit(path, "directory is in another module");
            } else {
                visit_dir(VisitDirArgs {
                    fs,
                    dir: &source,
                    prefix: &path,
                    tree,
                })?;
            }
        } else if entry.is_file {
            tree.valid.push((path, source));
        } else {
            tree.omit(path, NOT_REGULAR);
        }
    }
    Ok(())
}

fn fs_error(op: &str, err: &VfsError) -> String {
    let reason = match err.kind {
        VfsErrorKind::NotFound => "no such file or directory",
        VfsErrorKind::NotADirectory => "not a directory",
        VfsErrorKind::IsADirectory => "is a directory",
        VfsErrorKind::PermissionDenied => "permission denied",
        _ => err
            .message
            .split_once(" (os error ")
            .map_or(err.message.as_str(), |(reason, _)| reason),
    };
    let mut reason = reason.to_owned();
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    format!("{op} {}: {reason}", err.path.display())
}
