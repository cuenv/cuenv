//! Virtual filesystem abstraction supporting both OS and thread-safe in-memory backends.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use thiserror::Error;

/// Classification of virtual filesystem errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VfsErrorKind {
    NotFound,
    AlreadyExists,
    IsADirectory,
    NotADirectory,
    InvalidUtf8,
    InvalidPath,
    PermissionDenied,
    Io,
}

/// Error returned by [`FileSystem`] operations.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{kind:?} at '{}': {message}", path.display())]
pub struct VfsError {
    pub kind: VfsErrorKind,
    pub path: PathBuf,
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
    pub path: PathBuf,
    pub file_name: String,
    pub is_dir: bool,
    pub is_file: bool,
}

/// Result of probing a single directory during a `./...` wildcard walk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WildcardDirScan {
    pub has_cue: bool,
    pub has_cue_mod: bool,
    pub subdirs: Vec<PathBuf>,
}

/// Thread-safe filesystem abstraction used by the CUE loader and stdlib tooling.
pub trait FileSystem: Send + Sync {
    fn read_to_string(&self, path: &Path) -> Result<String, VfsError>;
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError>;
    fn exists(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError>;
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, VfsError>;

    fn is_file(&self, path: &Path) -> bool {
        self.exists(path) && !self.is_dir(path)
    }

    /// Scans one directory for a `./...` wildcard walk without requiring callers
    /// to sort entries or allocate `DirEntry` names for ignored files.
    fn scan_wildcard_dir(
        &self,
        path: &Path,
        skip_testdata: bool,
    ) -> Result<WildcardDirScan, VfsError> {
        let entries = self.read_dir(path)?;
        let mut scan = WildcardDirScan::default();
        for entry in entries {
            let name = entry.file_name.as_str();
            if name == "cue.mod" {
                scan.has_cue_mod = true;
                if skip_testdata {
                    return Ok(WildcardDirScan {
                        has_cue: false,
                        has_cue_mod: true,
                        subdirs: Vec::new(),
                    });
                }
                continue;
            }
            if !entry.is_dir {
                scan.has_cue |= name.ends_with(".cue");
                continue;
            }
            if name.starts_with('.')
                || name.starts_with('_')
                || (skip_testdata && name == "testdata")
            {
                continue;
            }
            scan.subdirs.push(entry.path);
        }
        Ok(scan)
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
    fn exists(&self, path: &Path) -> bool {
        (**self).exists(path)
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        (**self).is_dir(path)
    }

    #[inline]
    fn is_file(&self, path: &Path) -> bool {
        (**self).is_file(path)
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
        skip_testdata: bool,
    ) -> Result<WildcardDirScan, VfsError> {
        (**self).scan_wildcard_dir(path, skip_testdata)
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
    fn exists(&self, path: &Path) -> bool {
        (**self).exists(path)
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        (**self).is_dir(path)
    }

    #[inline]
    fn is_file(&self, path: &Path) -> bool {
        (**self).is_file(path)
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
        skip_testdata: bool,
    ) -> Result<WildcardDirScan, VfsError> {
        (**self).scan_wildcard_dir(path, skip_testdata)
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

    #[inline]
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    #[inline]
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntry>, VfsError> {
        let mut entries = Vec::new();
        let read_dir = std::fs::read_dir(path).map_err(|e| VfsError::from_io(path, e))?;
        for item in read_dir {
            let entry = item.map_err(|e| VfsError::from_io(path, e))?;
            let entry_path = entry.path();
            let file_type = entry.file_type().map_err(|e| VfsError::from_io(&entry_path, e))?;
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
        skip_testdata: bool,
    ) -> Result<WildcardDirScan, VfsError> {
        let read_dir = std::fs::read_dir(path).map_err(|e| VfsError::from_io(path, e))?;
        let mut scan = WildcardDirScan::default();
        for item in read_dir {
            let entry = item.map_err(|e| VfsError::from_io(path, e))?;
            let os_name = entry.file_name();
            let bytes = os_name.as_encoded_bytes();
            if bytes == b"cue.mod" {
                scan.has_cue_mod = true;
                if skip_testdata {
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
                }
                continue;
            }
            if bytes.starts_with(b".")
                || bytes.starts_with(b"_")
                || (skip_testdata && bytes == b"testdata")
            {
                continue;
            }
            scan.subdirs.push(entry.path());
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
    pub fn add_file(&self, path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
        let norm = normalize_virtual_path(path.as_ref());
        let mut guard = self.inner.write().expect("MemoryFileSystem lock poisoned");
        register_parents(&mut guard.dirs, &norm);
        guard.dirs.remove(&norm);
        guard.files.insert(norm, content.as_ref().to_vec());
    }

    /// Builder-style variant of [`Self::add_file`].
    pub fn with_file(self, path: impl AsRef<Path>, content: impl AsRef<[u8]>) -> Self {
        self.add_file(path, content);
        self
    }

    /// Creates a directory and all of its missing parent directories.
    pub fn add_dir(&self, path: impl AsRef<Path>) {
        let norm = normalize_virtual_path(path.as_ref());
        let mut guard = self.inner.write().expect("MemoryFileSystem lock poisoned");
        register_parents(&mut guard.dirs, &norm);
        guard.dirs.insert(norm);
    }

    /// Removes a file if present, returning `true` if it existed.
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
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        if let Some(data) = guard.files.get(&norm) {
            return Ok(data.clone());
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

    fn exists(&self, path: &Path) -> bool {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        guard.files.contains_key(&norm) || guard.dirs.contains(&norm)
    }

    fn is_dir(&self, path: &Path) -> bool {
        let norm = normalize_virtual_path(path);
        let guard = self.inner.read().expect("MemoryFileSystem lock poisoned");
        guard.dirs.contains(&norm)
    }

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
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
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
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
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
    let mut stack: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(seg) => {
                stack.push(seg.to_string_lossy().into_owned());
            }
            Component::Prefix(prefix) => {
                stack.push(prefix.as_os_str().to_string_lossy().into_owned());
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
            fs.read_to_string(Path::new("/pkg/./sub/../main.cue")).unwrap(),
            "package pkg\na: 1\n"
        );
        assert_eq!(
            fs.canonicalize(Path::new("pkg/sub/../main.cue")).unwrap(),
            PathBuf::from("/pkg/main.cue")
        );
        assert_eq!(
            fs.canonicalize(Path::new("/does/not/exist")).unwrap_err().kind,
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
            fs.read_to_string(Path::new("/bin/raw.dat")).unwrap_err().kind,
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
