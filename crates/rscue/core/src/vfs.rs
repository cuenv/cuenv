//! Virtual filesystem abstraction supporting both OS and thread-safe in-memory backends.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use thiserror::Error;

use crate::source::decode_owned_source;

/// Classification of virtual filesystem errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VfsErrorKind {
    /// The not found variant.
    NotFound,
    /// The already exists variant.
    AlreadyExists,
    /// The is a directory variant.
    IsADirectory,
    /// The not a directory variant.
    NotADirectory,
    /// The invalid utf8 variant.
    InvalidUtf8,
    /// The invalid path variant.
    InvalidPath,
    /// The permission denied variant.
    PermissionDenied,
    /// The io variant.
    Io,
}

/// Error returned by [`FileSystem`] operations.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{kind:?} at '{}': {message}", crate::rawarg::decode(.path.as_os_str()))]
pub struct VfsError {
    /// The kind.
    pub kind: VfsErrorKind,
    /// The path.
    pub path: PathBuf,
    /// The message.
    pub message: String,
}

impl VfsError {
    /// Creates a new [`VfsError`].
    pub fn new(kind: VfsErrorKind, path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            kind,
            path: path.into(),
            message: message.into(),
        }
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn from_io(path: &Path, err: std::io::Error) -> Self {
        let kind = match err.kind() {
            std::io::ErrorKind::NotFound => VfsErrorKind::NotFound,
            std::io::ErrorKind::AlreadyExists => VfsErrorKind::AlreadyExists,
            std::io::ErrorKind::PermissionDenied => VfsErrorKind::PermissionDenied,
            std::io::ErrorKind::InvalidData => VfsErrorKind::InvalidUtf8,
            std::io::ErrorKind::NotADirectory => VfsErrorKind::NotADirectory,
            std::io::ErrorKind::IsADirectory => VfsErrorKind::IsADirectory,
            _ => VfsErrorKind::Io,
        };
        Self::new(kind, path, err.to_string())
    }
}

/// Entry returned by [`FileSystem::read_dir`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirEntry {
    /// The path.
    pub path: PathBuf,
    /// The file name.
    pub file_name: String,
    /// The is dir.
    pub is_dir: bool,
    /// The is file.
    pub is_file: bool,
}

/// Result of probing a single directory during a `./...` wildcard walk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WildcardDirScan {
    /// The has cue.
    pub has_cue: bool,
    /// The has cue mod.
    pub has_cue_mod: bool,
    /// The subdirs.
    pub subdirs: Vec<PathBuf>,
}

/// Controls directory filtering during recursive (`...`) wildcard walks.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct WildcardScanOptions {
    /// Skip `testdata` directories and abort early on nested `cue.mod`.
    pub skip_testdata: bool,
    /// Skip well-known dependency/build directories (`node_modules`, Cargo/Maven `target`,
    /// Zig `zig-out`/`zig-cache`) when their project markers are present.
    pub prune_build_dirs: bool,
}

/// File kind and regular file size without following a final symlink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMetadata {
    /// The file variant.
    File {
        /// The len.
        len: u64,
    },
    /// The directory variant.
    Directory,
    /// The symlink variant.
    Symlink,
    /// The other variant.
    Other,
}

/// Thread-safe filesystem abstraction used by the CUE loader and stdlib tooling.
pub trait FileSystem: Send + Sync {
    /// Reads to string.
    ///
    /// # Errors
    ///
    /// Returns an error if read to string fails.
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError>;
    /// Reads bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if read bytes fails.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError>;
    /// Returns the exists.
    fn exists(&self, path: &Path) -> bool;
    /// Returns whether dir holds.
    fn is_dir(&self, path: &Path) -> bool;
    /// Reads dir.
    ///
    /// # Errors
    ///
    /// Returns an error if read dir fails.
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError>;
    /// Returns the canonicalize.
    ///
    /// # Errors
    ///
    /// Returns an error if canonicalize fails.
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError>;

    /// Reads a source file with BOM detection and lossy decoding.
    ///
    /// # Errors
    ///
    /// Returns an error if read source fails.
    fn read_source(&self, path: &Path) -> Result<String, VfsError> {
        self.read_bytes(path).map(decode_owned_source)
    }

    /// Reads metadata without opening the file or following a final symlink.
    ///
    /// # Errors
    ///
    /// Returns an error if symlink metadata fails.
    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        Err(VfsError::new(
            VfsErrorKind::Io,
            path,
            "metadata not supported",
        ))
    }

    /// Reads at most `limit` bytes from a file.
    ///
    /// # Errors
    ///
    /// Returns an error if read bytes limited fails.
    fn read_bytes_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>, VfsError> {
        let mut bytes = self.read_bytes(path)?;
        bytes.truncate(limit);
        Ok(bytes)
    }

    /// Returns whether file holds.
    fn is_file(&self, path: &Path) -> bool {
        self.exists(path) && !self.is_dir(path)
    }

    /// Scans one directory for a `./...` wildcard walk without requiring callers
    /// to sort entries or allocate `DirEntry` names for ignored files.
    ///
    /// # Errors
    ///
    /// Returns an error if scan wildcard dir fails.
    fn scan_wildcard_dir(
        &self,
        path: &Path,
        options: WildcardScanOptions,
    ) -> Result<WildcardDirScan, VfsError> {
        let entries = self.read_dir(path)?;
        let mut scan = WildcardDirScan::default();
        let mut has_target_marker = false;
        let mut has_zig_marker = false;
        let mut saw_target_dir = false;
        let mut saw_zig_dir = false;
        for entry in entries {
            let name = entry.file_name.as_str();
            if name == "cue.mod" {
                scan.has_cue_mod = true;
                if options.skip_testdata {
                    return Ok(WildcardDirScan {
                        has_cue: false,
                        has_cue_mod: true,
                        subdirs: Vec::new(),
                    });
                }
                continue;
            }
            if !entry.is_dir {
                if std::path::Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
                {
                    scan.has_cue = true;
                } else if options.prune_build_dirs {
                    match name {
                        "Cargo.toml" | "pom.xml" => has_target_marker = true,
                        "build.zig" => has_zig_marker = true,
                        _ => {}
                    }
                }
                continue;
            }
            if name.starts_with('.')
                || name.starts_with('_')
                || (options.skip_testdata && name == "testdata")
                || (options.prune_build_dirs && name == "node_modules")
            {
                continue;
            }
            if options.prune_build_dirs {
                match name {
                    "target" => saw_target_dir = true,
                    "zig-out" | "zig-cache" => saw_zig_dir = true,
                    _ => {}
                }
            }
            scan.subdirs.push(entry.path);
        }
        if has_target_marker && saw_target_dir {
            scan.subdirs
                .retain(|p| p.file_name().and_then(|n| n.to_str()) != Some("target"));
        }
        if has_zig_marker && saw_zig_dir {
            scan.subdirs.retain(|p| {
                !matches!(
                    p.file_name().and_then(|n| n.to_str()),
                    Some("zig-out" | "zig-cache")
                )
            });
        }
        Ok(scan)
    }

    /// Reports whether the path is a directory without following a final symlink.
    fn is_dir_no_follow(&self, path: &Path) -> bool {
        self.is_dir(path)
    }

    /// Reports whether the path resolves to a regular file.
    fn is_regular_file(&self, path: &Path) -> bool {
        self.is_file(path)
    }

    /// Like [`Self::exists`], but reports errors other than "not found" (such as a permission
    /// error) instead of treating the path as absent, like [`Path::try_exists`].
    ///
    /// # Errors
    ///
    /// Returns an error if try exists fails.
    fn try_exists(&self, path: &Path) -> Result<bool, VfsError> {
        Ok(self.exists(path))
    }
}

impl<F: FileSystem + ?Sized> FileSystem for &F {
    #[inline]
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError> {
        (**self).read_to_string(path)
    }

    #[inline]
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        (**self).read_bytes(path)
    }

    #[inline]
    fn read_source(&self, path: &Path) -> Result<String, VfsError> {
        (**self).read_source(path)
    }

    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        (**self).symlink_metadata(path)
    }

    fn read_bytes_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>, VfsError> {
        (**self).read_bytes_limited(path, limit)
    }

    #[inline]
    fn exists(&self, path: &Path) -> bool {
        (**self).exists(path)
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        (**self).is_dir(path)
    }

    #[inline]
    fn is_dir_no_follow(&self, path: &Path) -> bool {
        (**self).is_dir_no_follow(path)
    }

    #[inline]
    fn is_regular_file(&self, path: &Path) -> bool {
        (**self).is_regular_file(path)
    }

    #[inline]
    fn is_file(&self, path: &Path) -> bool {
        (**self).is_file(path)
    }

    #[inline]
    fn try_exists(&self, path: &Path) -> Result<bool, VfsError> {
        (**self).try_exists(path)
    }

    #[inline]
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        (**self).read_dir(path)
    }

    #[inline]
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError> {
        (**self).canonicalize(path)
    }

    #[inline]
    fn scan_wildcard_dir(
        &self,
        path: &Path,
        options: WildcardScanOptions,
    ) -> Result<WildcardDirScan, VfsError> {
        (**self).scan_wildcard_dir(path, options)
    }
}

impl<F: FileSystem + ?Sized> FileSystem for Arc<F> {
    #[inline]
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError> {
        (**self).read_to_string(path)
    }

    #[inline]
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        (**self).read_bytes(path)
    }

    #[inline]
    fn read_source(&self, path: &Path) -> Result<String, VfsError> {
        (**self).read_source(path)
    }

    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        (**self).symlink_metadata(path)
    }

    fn read_bytes_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>, VfsError> {
        (**self).read_bytes_limited(path, limit)
    }

    #[inline]
    fn exists(&self, path: &Path) -> bool {
        (**self).exists(path)
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        (**self).is_dir(path)
    }

    #[inline]
    fn is_dir_no_follow(&self, path: &Path) -> bool {
        (**self).is_dir_no_follow(path)
    }

    #[inline]
    fn is_regular_file(&self, path: &Path) -> bool {
        (**self).is_regular_file(path)
    }

    #[inline]
    fn is_file(&self, path: &Path) -> bool {
        (**self).is_file(path)
    }

    #[inline]
    fn try_exists(&self, path: &Path) -> Result<bool, VfsError> {
        (**self).try_exists(path)
    }

    #[inline]
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        (**self).read_dir(path)
    }

    #[inline]
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError> {
        (**self).canonicalize(path)
    }

    #[inline]
    fn scan_wildcard_dir(
        &self,
        path: &Path,
        options: WildcardScanOptions,
    ) -> Result<WildcardDirScan, VfsError> {
        (**self).scan_wildcard_dir(path, options)
    }
}

/// Real OS filesystem implementation backed by `std::fs`.
#[derive(Copy, Clone, Debug, Default)]
pub struct OsFileSystem;

impl FileSystem for OsFileSystem {
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError> {
        std::fs::read_to_string(path).map_err(|e| VfsError::from_io(path, e))
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        std::fs::read(path).map_err(|e| VfsError::from_io(path, e))
    }

    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        let metadata = std::fs::symlink_metadata(path).map_err(|e| VfsError::from_io(path, e))?;
        let kind = metadata.file_type();
        Ok(if kind.is_file() {
            FileMetadata::File {
                len: metadata.len(),
            }
        } else if kind.is_dir() {
            FileMetadata::Directory
        } else if kind.is_symlink() {
            FileMetadata::Symlink
        } else {
            FileMetadata::Other
        })
    }

    fn read_bytes_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>, VfsError> {
        let file = std::fs::File::open(path).map_err(|e| VfsError::from_io(path, e))?;
        let mut bytes = Vec::new();
        file.take(limit as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| VfsError::from_io(path, e))?;
        Ok(bytes)
    }

    #[inline]
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    #[inline]
    fn try_exists(&self, path: &Path) -> Result<bool, VfsError> {
        path.try_exists().map_err(|e| VfsError::from_io(path, e))
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_dir_no_follow(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
    }

    fn is_regular_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        let mut entries = Vec::new();
        let read_dir = std::fs::read_dir(path).map_err(|e| VfsError::from_io(path, e))?;
        for item in read_dir {
            let entry = item.map_err(|e| VfsError::from_io(path, e))?;
            let entry_path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| VfsError::from_io(&entry_path, e))?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            entries.push(DirEntry {
                path: entry_path,
                file_name,
                is_dir: file_type.is_dir(),
                is_file: file_type.is_file(),
            });
        }
        entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
        Ok(entries)
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError> {
        std::fs::canonicalize(path).map_err(|e| VfsError::from_io(path, e))
    }

    fn scan_wildcard_dir(
        &self,
        path: &Path,
        options: WildcardScanOptions,
    ) -> Result<WildcardDirScan, VfsError> {
        let read_dir = std::fs::read_dir(path).map_err(|e| VfsError::from_io(path, e))?;
        let mut scan = WildcardDirScan::default();
        let mut has_target_marker = false;
        let mut has_zig_marker = false;
        let mut saw_target_dir = false;
        let mut saw_zig_dir = false;
        for item in read_dir {
            let entry = item.map_err(|e| VfsError::from_io(path, e))?;
            let os_name = entry.file_name();
            let bytes = os_name.as_encoded_bytes();
            if bytes == b"cue.mod" {
                scan.has_cue_mod = true;
                if options.skip_testdata {
                    return Ok(WildcardDirScan {
                        has_cue: false,
                        has_cue_mod: true,
                        subdirs: Vec::new(),
                    });
                }
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|e| VfsError::from_io(&entry.path(), e))?;
            if !file_type.is_dir() {
                if bytes.ends_with(b".cue") {
                    scan.has_cue = true;
                } else if options.prune_build_dirs {
                    match bytes {
                        b"Cargo.toml" | b"pom.xml" => has_target_marker = true,
                        b"build.zig" => has_zig_marker = true,
                        _ => {}
                    }
                }
                continue;
            }
            if bytes.starts_with(b".")
                || bytes.starts_with(b"_")
                || (options.skip_testdata && bytes == b"testdata")
                || (options.prune_build_dirs && bytes == b"node_modules")
            {
                continue;
            }
            if options.prune_build_dirs {
                match bytes {
                    b"target" => saw_target_dir = true,
                    b"zig-out" | b"zig-cache" => saw_zig_dir = true,
                    _ => {}
                }
            }
            scan.subdirs.push(entry.path());
        }
        if has_target_marker && saw_target_dir {
            scan.subdirs.retain(|p| {
                p.file_name()
                    .is_none_or(|n| n.as_encoded_bytes() != b"target")
            });
        }
        if has_zig_marker && saw_zig_dir {
            scan.subdirs.retain(|p| {
                p.file_name()
                    .is_none_or(|n| !matches!(n.as_encoded_bytes(), b"zig-out" | b"zig-cache"))
            });
        }
        Ok(scan)
    }
}

#[derive(Debug, Default)]
struct MemoryFsInner {
    files: BTreeMap<PathBuf, Vec<u8>>,
    dirs: BTreeSet<PathBuf>,
}

/// Thread-safe in-memory [`FileSystem`] for deterministic unit tests and sandboxed runs.
#[derive(Debug)]
pub struct MemoryFileSystem {
    inner: RwLock<MemoryFsInner>,
}

impl MemoryFileSystem {
    /// Creates an empty [`MemoryFileSystem`] rooted at `/`.
    #[must_use]
    pub fn new() -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert(PathBuf::from("/"));
        Self {
            inner: RwLock::new(MemoryFsInner {
                files: BTreeMap::new(),
                dirs,
            }),
        }
    }

    /// Inserts or overwrites a file, creating all parent directories automatically.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn add_file(&self, path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
        let norm = normalize_virtual_path(path.as_ref());
        let mut guard = self.inner.write().expect("MemoryFileSystem lock poisoned");
        register_parents(&mut guard.dirs, &norm);
        guard.dirs.remove(&norm);
        guard.files.insert(norm, content.as_ref().to_vec());
    }

    /// Builder-style variant of [`Self::add_file`].
    #[must_use]
    pub fn with_file(self, path: impl AsRef<Path>, content: impl AsRef<[u8]>) -> Self {
        self.add_file(path, content);
        self
    }

    /// Creates a directory and all of its missing parent directories.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn add_dir(&self, path: impl AsRef<Path>) {
        let norm = normalize_virtual_path(path.as_ref());
        let mut guard = self.inner.write().expect("MemoryFileSystem lock poisoned");
        register_parents(&mut guard.dirs, &norm);
        guard.dirs.insert(norm);
    }

    /// Removes a file if present, returning `true` if it existed.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn remove_file(&self, path: impl AsRef<Path>) -> bool {
        let norm = normalize_virtual_path(path.as_ref());
        let mut guard = self.inner.write().expect("MemoryFileSystem lock poisoned");
        guard.files.remove(&norm).is_some()
    }
}

impl Default for MemoryFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for MemoryFileSystem {
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError> {
        let bytes = self.read_bytes(path)?;
        String::from_utf8(bytes)
            .map_err(|e| VfsError::new(VfsErrorKind::InvalidUtf8, path, e.to_string()))
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        self.read_bytes_limited(path, usize::MAX)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn read_bytes_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>, VfsError> {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        if let Some(data) = guard.files.get(&norm) {
            return Ok(data[..data.len().min(limit)].to_vec());
        }
        if guard.dirs.contains(&norm) {
            return Err(VfsError::new(
                VfsErrorKind::IsADirectory,
                path,
                "path is a directory",
            ));
        }
        Err(VfsError::new(
            VfsErrorKind::NotFound,
            path,
            "file not found",
        ))
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        if let Some(data) = guard.files.get(&norm) {
            return Ok(FileMetadata::File {
                len: data.len() as u64,
            });
        }
        if guard.dirs.contains(&norm) {
            return Ok(FileMetadata::Directory);
        }
        Err(VfsError::new(
            VfsErrorKind::NotFound,
            path,
            "file not found",
        ))
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn exists(&self, path: &Path) -> bool {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        guard.files.contains_key(&norm) || guard.dirs.contains(&norm)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn is_dir(&self, path: &Path) -> bool {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        guard.dirs.contains(&norm)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        if guard.files.contains_key(&norm) {
            return Err(VfsError::new(
                VfsErrorKind::NotADirectory,
                path,
                "path is a file, not a directory",
            ));
        }
        if !guard.dirs.contains(&norm) {
            return Err(VfsError::new(
                VfsErrorKind::NotFound,
                path,
                "directory not found",
            ));
        }

        let mut entries = Vec::new();
        for dir_path in &guard.dirs {
            if dir_path != &norm && dir_path.parent() == Some(norm.as_path()) {
                let file_name = dir_path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned());
                entries.push(DirEntry {
                    path: dir_path.clone(),
                    file_name,
                    is_dir: true,
                    is_file: false,
                });
            }
        }
        for file_path in guard.files.keys() {
            if file_path.parent() == Some(norm.as_path()) {
                let file_name = file_path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned());
                entries.push(DirEntry {
                    path: file_path.clone(),
                    file_name,
                    is_dir: false,
                    is_file: true,
                });
            }
        }
        entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
        Ok(entries)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError> {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        if guard.files.contains_key(&norm) || guard.dirs.contains(&norm) {
            Ok(norm)
        } else {
            Err(VfsError::new(
                VfsErrorKind::NotFound,
                path,
                "path does not exist",
            ))
        }
    }
}

fn normalize_virtual_path(path: &Path) -> PathBuf {
    let mut stack = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(seg) => {
                stack.push(seg);
            }
            Component::Prefix(prefix) => {
                stack.push(prefix.as_os_str());
            }
        }
    }
    let mut out = PathBuf::from("/");
    for seg in stack {
        out.push(seg);
    }
    out
}

fn register_parents(dirs: &mut BTreeSet<PathBuf>, path: &Path) {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if !dirs.insert(p.to_path_buf()) {
            break;
        }
        cur = p.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn adapters_forward_custom_is_file() {
        struct SpecialFileSystem;

        impl FileSystem for SpecialFileSystem {
            fn read_to_string(&self, _: &Path) -> Result<String, VfsError> {
                unreachable!()
            }

            fn read_bytes(&self, _: &Path) -> Result<Vec<u8>, VfsError> {
                unreachable!()
            }

            fn exists(&self, _: &Path) -> bool {
                true
            }

            fn is_dir(&self, _: &Path) -> bool {
                false
            }

            fn is_file(&self, _: &Path) -> bool {
                false
            }

            fn read_dir(&self, _: &Path) -> Result<Vec<DirEntry>, VfsError> {
                unreachable!()
            }

            fn canonicalize(&self, _: &Path) -> Result<PathBuf, VfsError> {
                unreachable!()
            }
        }

        let path = Path::new("special");
        let fs: Arc<dyn FileSystem> = Arc::new(SpecialFileSystem);
        let borrowed = fs.as_ref();
        assert!(fs.exists(path) && !fs.is_dir(path));
        assert!(!FileSystem::is_file(&borrowed, path));
        assert!(!FileSystem::is_file(&fs, path));
    }

    #[test]
    fn memory_fs_crud_canonicalize_and_threads() {
        let fs = Arc::new(
            MemoryFileSystem::new()
                .with_file("/cue.mod/module.cue", "module: \"example.com/app\"\n")
                .with_file("/pkg/main.cue", "package pkg\na: 1\n")
                .with_file("pkg/sub/helper.cue", "package sub\nb: 2\n"),
        );

        assert!(fs.exists(Path::new("/cue.mod/module.cue")));
        assert!(fs.is_dir(Path::new("/pkg")));
        assert!(fs.is_dir(Path::new("pkg/sub")));
        assert!(!fs.is_dir(Path::new("/pkg/main.cue")));
        assert!(fs.is_file(Path::new("/pkg/main.cue")));

        assert_eq!(
            fs.read_to_string(Path::new("/pkg/./sub/../main.cue"))
                .unwrap(),
            "package pkg\na: 1\n"
        );
        assert_eq!(
            fs.canonicalize(Path::new("pkg/sub/../main.cue")).unwrap(),
            PathBuf::from("/pkg/main.cue")
        );
        assert_eq!(
            fs.canonicalize(Path::new("/does/not/exist"))
                .unwrap_err()
                .kind,
            VfsErrorKind::NotFound
        );

        let entries = fs.read_dir(Path::new("/pkg")).unwrap();
        let names: Vec<(&str, bool)> = entries
            .iter()
            .map(|e| (e.file_name.as_str(), e.is_dir))
            .collect();
        assert_eq!(names, vec![("main.cue", false), ("sub", true)]);

        // Invalid UTF-8 handling
        fs.add_file("/bin/raw.dat", [0xff, 0xfe]);
        assert_eq!(
            fs.read_bytes(Path::new("/bin/raw.dat")).unwrap(),
            vec![0xff, 0xfe]
        );
        assert_eq!(
            fs.read_to_string(Path::new("/bin/raw.dat"))
                .unwrap_err()
                .kind,
            VfsErrorKind::InvalidUtf8
        );

        // Thread safety across threads (`Send + Sync`)
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let fs_ref: Arc<dyn FileSystem> = Arc::clone(&fs) as Arc<dyn FileSystem>;
                let mem_ref = Arc::clone(&fs);
                thread::spawn(move || {
                    mem_ref.add_file(format!("/threads/t{i}.cue"), format!("v: {i}\n"));
                    let content = fs_ref
                        .read_to_string(Path::new(&format!("/threads/t{i}.cue")))
                        .unwrap();
                    assert_eq!(content, format!("v: {i}\n"));
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}
