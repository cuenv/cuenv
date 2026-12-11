//! Local CUE module cache discovery, Go-compatible case escaping, and zip extraction.

use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use rscue_core::{FileSystem, MemoryFileSystem};
use zip::ZipArchive;

use crate::error::LoaderError;
use crate::import_path::join_slash_subpath;
use crate::registry::DownloadedModuleArchive;

/// Resolves and manages the CUE module cache directory layout (`mod/extract` and `mod/download`).
///
/// Matches official Go `cue` cache conventions:
/// 1. `$CUE_CACHE_DIR/mod`
/// 2. `$XDG_CACHE_HOME/cue/mod`
/// 3. `$HOME/.cache/cue/mod`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueCacheLayout {
    /// Root `mod` directory containing `extract/` and `download/`.
    pub mod_dir: PathBuf,
}

impl CueCacheLayout {
    /// Creates a cache layout rooted at `<cue_cache_dir>/mod`.
    pub fn from_cue_cache_dir(cue_cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            mod_dir: cue_cache_dir.into().join("mod"),
        }
    }

    /// Creates a cache layout directly from a `.../cue/mod` directory.
    pub fn from_mod_dir(mod_dir: impl Into<PathBuf>) -> Self {
        Self {
            mod_dir: mod_dir.into(),
        }
    }

    /// Discovers the CUE module cache directory from environment variables.
    pub fn discover_from_env() -> Option<Self> {
        if let Ok(dir) = std::env::var("CUE_CACHE_DIR")
            && !dir.is_empty()
        {
            return Some(Self::from_cue_cache_dir(dir));
        }
        if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
            && !xdg.is_empty()
        {
            return Some(Self::from_mod_dir(PathBuf::from(xdg).join("cue/mod")));
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return Some(Self::from_mod_dir(
                PathBuf::from(home).join(".cache/cue/mod"),
            ));
        }
        None
    }

    /// Returns `<mod_dir>/extract`.
    pub fn extract_root(&self) -> PathBuf {
        self.mod_dir.join("extract")
    }

    /// Returns `<mod_dir>/download`.
    pub fn download_root(&self) -> PathBuf {
        self.mod_dir.join("download")
    }

    /// Returns the extracted module directory:
    /// `<mod_dir>/extract/<escaped_base_module>@<escaped_version>`.
    pub fn extract_dir(&self, base_module: &str, version: &str) -> Result<PathBuf, LoaderError> {
        let esc_mod = escape_cue_path(base_module)?;
        let esc_ver = escape_cue_version(version)?;
        let leaf = format!("{esc_mod}@{esc_ver}");
        Ok(join_slash_subpath(&self.extract_root(), &leaf))
    }

    /// Returns `<mod_dir>/download/<escaped_base_module>/@v/<escaped_version>.<suffix>`.
    pub fn download_file(
        &self,
        base_module: &str,
        version: &str,
        suffix: &str,
    ) -> Result<PathBuf, LoaderError> {
        let esc_mod = escape_cue_path(base_module)?;
        let esc_ver = escape_cue_version(version)?;
        let rel = format!("{esc_mod}/@v/{esc_ver}.{suffix}");
        Ok(join_slash_subpath(&self.download_root(), &rel))
    }

    /// Checks via `fs` whether `base_module@version` is completely extracted in the cache.
    pub fn find_extracted<F: FileSystem>(
        &self,
        fs: &F,
        base_module: &str,
        version: &str,
    ) -> Result<Option<PathBuf>, LoaderError> {
        let dir = self.extract_dir(base_module, version)?;
        if !fs.is_dir(&dir) {
            return Ok(None);
        }
        let partial = self.download_file(base_module, version, "partial")?;
        if fs.exists(&partial) {
            return Ok(None);
        }
        Ok(Some(dir))
    }

    /// Ensures `base_module@version` is extracted on disk, calling `download` only when neither
    /// the extracted directory nor a cached `.zip` / `.mod` pair exists. Mirrors Go `cue`'s
    /// `modcache.Fetch`:
    ///
    /// - `download/<module>/@v/<version>.lock` is held (an OS advisory lock, the same kind Go
    ///   `cue` takes) while downloading and extracting, so concurrent `rscue` and `cue`
    ///   processes never race; the cache is re-checked after acquiring it.
    /// - A `.partial` marker exists while extracting; a directory left with one by a crashed
    ///   writer is removed and extracted again.
    /// - Extracted directories are made read-only; use [`remove_cache_dir`] to delete them.
    pub fn ensure_extracted<D>(
        &self,
        base_module: &str,
        version: &str,
        download: D,
    ) -> Result<PathBuf, LoaderError>
    where
        D: FnOnce() -> Result<DownloadedModuleArchive, LoaderError>,
    {
        let dir = self.extract_dir(base_module, version)?;
        let partial_path = self.download_file(base_module, version, "partial")?;
        let is_extracted = || dir.is_dir() && !partial_path.exists();
        if is_extracted() {
            return Ok(dir);
        }
        let _lock = self.lock_version(base_module, version)?;
        if is_extracted() {
            return Ok(dir);
        }

        let zip_path = self.download_file(base_module, version, "zip")?;
        let mod_path = self.download_file(base_module, version, "mod")?;
        let entries = if zip_path.is_file() && mod_path.is_file() {
            let zip_bytes = std::fs::read(&zip_path).map_err(|e| cache_error(&zip_path, e))?;
            read_validated_zip_entries(&zip_bytes)?
        } else {
            let archive = download()?;
            // Validate before caching so a corrupt archive is never reused.
            let entries = read_validated_zip_entries(&archive.zip_bytes)?;
            write_atomic(&mod_path, &archive.module_file_bytes)?;
            write_atomic(&zip_path, &archive.zip_bytes)?;
            entries
        };

        // Safe under the lock: any existing directory was left by a writer that is gone.
        remove_cache_dir(&dir).map_err(|e| cache_error(&dir, e))?;
        std::fs::write(&partial_path, b"").map_err(|e| cache_error(&partial_path, e))?;
        if let Err(err) = write_entries_to_disk(&dir, entries) {
            if remove_cache_dir(&dir).is_ok() {
                let _ = std::fs::remove_file(&partial_path);
            }
            return Err(err);
        }
        std::fs::remove_file(&partial_path).map_err(|e| cache_error(&partial_path, e))?;
        make_dirs_read_only(&dir);
        Ok(dir)
    }

    /// Extracts an already downloaded module archive into the disk cache (see [`Self::ensure_extracted`]).
    pub fn write_extracted_to_disk(
        &self,
        base_module: &str,
        version: &str,
        mod_file_bytes: &[u8],
        zip_bytes: &[u8],
    ) -> Result<PathBuf, LoaderError> {
        self.ensure_extracted(base_module, version, || {
            Ok(DownloadedModuleArchive {
                module_file_bytes: mod_file_bytes.to_vec(),
                zip_bytes: zip_bytes.to_vec(),
            })
        })
    }

    /// Takes the exclusive per-version lock file; released when the returned file is dropped.
    fn lock_version(&self, base_module: &str, version: &str) -> Result<File, LoaderError> {
        let path = self.download_file(base_module, version, "lock")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| cache_error(parent, e))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| cache_error(&path, e))?;
        file.lock().map_err(|e| cache_error(&path, e))?;
        Ok(file)
    }

    /// Extracts a downloaded module `.zip` archive directly into a [`MemoryFileSystem`]
    /// at `extract_dir(base_module, version)` (useful for hermetic tests).
    pub fn write_extracted_to_memory(
        &self,
        mem_fs: &MemoryFileSystem,
        base_module: &str,
        version: &str,
        mod_file_bytes: &[u8],
        zip_bytes: &[u8],
    ) -> Result<PathBuf, LoaderError> {
        let extract_dir = self.extract_dir(base_module, version)?;
        let mod_path = self.download_file(base_module, version, "mod")?;
        let zip_path = self.download_file(base_module, version, "zip")?;
        mem_fs.add_dir(&extract_dir);

        let entries = read_validated_zip_entries(zip_bytes)?;
        for (rel_path, contents) in entries {
            mem_fs.add_file(extract_dir.join(rel_path), contents);
        }
        mem_fs.add_file(mod_path, mod_file_bytes);
        mem_fs.add_file(zip_path, zip_bytes);
        Ok(extract_dir)
    }
}

fn cache_error(path: &Path, err: std::io::Error) -> LoaderError {
    LoaderError::CacheError {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

/// Writes via a process-unique temporary file and a rename, so readers never see partial data.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), LoaderError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cache_error(parent, e))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data).map_err(|e| cache_error(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        cache_error(path, e)
    })
}

fn write_entries_to_disk(dir: &Path, entries: Vec<(PathBuf, Vec<u8>)>) -> Result<(), LoaderError> {
    std::fs::create_dir_all(dir).map_err(|e| cache_error(dir, e))?;
    for (rel_path, contents) in entries {
        let dest = dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| cache_error(parent, e))?;
        }
        std::fs::write(&dest, contents).map_err(|e| cache_error(&dest, e))?;
    }
    Ok(())
}

/// Directories under `dir` (including `dir`), parents before children; symlinks are not followed.
fn collect_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    out.push(dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            collect_dirs(&entry.path(), out);
        }
    }
}

/// Best-effort removal of write permission from `dir` and its subdirectories, like Go `cue`.
fn make_dirs_read_only(dir: &Path) {
    let mut dirs = Vec::new();
    collect_dirs(dir, &mut dirs);
    for dir in dirs.iter().rev() {
        if let Ok(meta) = std::fs::metadata(dir) {
            let mut perms = meta.permissions();
            perms.set_readonly(true);
            let _ = std::fs::set_permissions(dir, perms);
        }
    }
}

/// Removes a directory written by the module cache (whose directories are read-only), like
/// Go `cue`'s `modcache.RemoveAll`. A missing directory is not an error.
pub fn remove_cache_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut dirs = Vec::new();
    collect_dirs(dir, &mut dirs);
    for dir in &dirs {
        if let Ok(meta) = std::fs::metadata(dir) {
            let _ = std::fs::set_permissions(dir, owner_writable(meta.permissions()));
        }
    }
    std::fs::remove_dir_all(dir)
}

#[cfg(unix)]
fn owner_writable(perms: std::fs::Permissions) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    std::fs::Permissions::from_mode(perms.mode() | 0o700)
}

#[cfg(not(unix))]
fn owner_writable(mut perms: std::fs::Permissions) -> std::fs::Permissions {
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    perms
}

/// Validates and reads all regular file entries from a CUE module zip archive.
pub fn read_validated_zip_entries(zip_bytes: &[u8]) -> Result<Vec<(PathBuf, Vec<u8>)>, LoaderError> {
    const MAX_TOTAL_UNCOMPRESSED: u64 = 500 * 1024 * 1024;
    let cursor = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(cursor).map_err(|e| LoaderError::ZipError {
        message: format!("invalid zip archive: {e}"),
    })?;

    let mut total_bytes: u64 = 0;
    let mut out = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| LoaderError::ZipError {
            message: format!("failed to read zip entry #{i}: {e}"),
        })?;
        if file.is_dir() {
            continue;
        }
        let raw_name = file.name().to_owned();
        if raw_name.contains('\\') || raw_name.starts_with('/') {
            return Err(LoaderError::ZipError {
                message: format!("unsafe zip entry path '{raw_name}'"),
            });
        }
        let Some(rel_path) = file.enclosed_name() else {
            return Err(LoaderError::ZipError {
                message: format!("zip path traversal rejected: '{raw_name}'"),
            });
        };
        if rel_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(LoaderError::ZipError {
                message: format!("unsafe zip entry path '{raw_name}'"),
            });
        }

        if let Some(mode) = file.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(LoaderError::ZipError {
                message: format!("symlinks are disallowed in module zips: '{raw_name}'"),
            });
        }

        total_bytes = total_bytes.saturating_add(file.size());
        if total_bytes > MAX_TOTAL_UNCOMPRESSED {
            return Err(LoaderError::ZipError {
                message: "module zip exceeds 500 MiB uncompressed limit".to_owned(),
            });
        }

        let mut buf = Vec::with_capacity(file.size().min(16 * 1024 * 1024) as usize);
        file.read_to_end(&mut buf).map_err(|e| LoaderError::ZipError {
            message: format!("failed to decompress '{raw_name}': {e}"),
        })?;
        out.push((rel_path, buf));
    }
    Ok(out)
}

/// Escapes a CUE module path for the disk cache using Go `cue`'s `!`-lowercase rule.
pub fn escape_cue_path(path: &str) -> Result<String, LoaderError> {
    if path.is_empty() {
        return Err(LoaderError::InvalidImportPath {
            path: path.to_owned(),
            reason: "empty module path".to_owned(),
        });
    }
    escape_ascii_upper(path).map_err(|reason| LoaderError::InvalidImportPath {
        path: path.to_owned(),
        reason,
    })
}

/// Escapes a CUE module version for the disk cache (`v1.0.0-PRE` -> `v1.0.0-!p!r!e`).
pub fn escape_cue_version(version: &str) -> Result<String, LoaderError> {
    if version.is_empty() {
        return Err(LoaderError::InvalidImportPath {
            path: version.to_owned(),
            reason: "empty module version".to_owned(),
        });
    }
    escape_ascii_upper(version).map_err(|reason| LoaderError::InvalidImportPath {
        path: version.to_owned(),
        reason,
    })
}

fn escape_ascii_upper(s: &str) -> Result<String, String> {
    let mut has_upper = false;
    for b in s.bytes() {
        if b == b'!' || !b.is_ascii() {
            return Err(format!("disallowed character in cache path '{s}'"));
        }
        if b.is_ascii_uppercase() {
            has_upper = true;
        }
    }
    if !has_upper {
        return Ok(s.to_owned());
    }
    let mut out = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        if b.is_ascii_uppercase() {
            out.push('!');
            out.push(b.to_ascii_lowercase() as char);
        } else {
            out.push(b as char);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn case_escaping_matches_go_cue_cache_layout() {
        assert_eq!(
            escape_cue_path("github.com/cuenv/cuenv").unwrap(),
            "github.com/cuenv/cuenv"
        );
        assert_eq!(
            escape_cue_path("github.com/AcmeCorp/Mod").unwrap(),
            "github.com/!acme!corp/!mod"
        );
        assert_eq!(
            escape_cue_version("v1.0.0-PRE.1").unwrap(),
            "v1.0.0-!p!r!e.1"
        );
        assert!(escape_cue_version("v1.0.0!bad").is_err());

        let layout = CueCacheLayout::from_cue_cache_dir("/tmp/cue-cache");
        assert_eq!(
            layout
                .extract_dir("github.com/cuenv/cuenv", "v0.86.0")
                .unwrap(),
            PathBuf::from("/tmp/cue-cache/mod/extract/github.com/cuenv/cuenv@v0.86.0")
        );
        assert_eq!(
            layout
                .download_file("github.com/cuenv/cuenv", "v0.86.0", "zip")
                .unwrap(),
            PathBuf::from("/tmp/cue-cache/mod/download/github.com/cuenv/cuenv/@v/v0.86.0.zip")
        );
    }

    #[test]
    fn zip_extraction_to_memory_fs_and_partial_guard() {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("cue.mod/module.cue", opts).unwrap();
            zw.write_all(b"module: \"example.com/pkg@v0\"\nlanguage: version: \"v0.18.0\"\n")
                .unwrap();
            zw.start_file("schema/base.cue", opts).unwrap();
            zw.write_all(b"package schema\n#Base: {}\n").unwrap();
            zw.finish().unwrap();
        }

        let layout = CueCacheLayout::from_cue_cache_dir("/cache");
        let mem = MemoryFileSystem::new();
        let extracted = layout
            .write_extracted_to_memory(
                &mem,
                "example.com/pkg",
                "v0.1.0",
                b"module: \"example.com/pkg@v0\"\n",
                &buf,
            )
            .unwrap();

        assert_eq!(
            layout
                .find_extracted(&mem, "example.com/pkg", "v0.1.0")
                .unwrap(),
            Some(extracted.clone())
        );
        assert!(mem.exists(&extracted.join("schema/base.cue")));

        // Partial marker invalidates extraction
        let partial = layout
            .download_file("example.com/pkg", "v0.1.0", "partial")
            .unwrap();
        mem.add_file(partial, b"");
        assert_eq!(
            layout
                .find_extracted(&mem, "example.com/pkg", "v0.1.0")
                .unwrap(),
            None
        );
    }

    #[test]
    fn rejects_zip_slip_traversal() {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../evil.cue", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        assert!(matches!(
            read_validated_zip_entries(&buf),
            Err(LoaderError::ZipError { .. })
        ));
    }
}
