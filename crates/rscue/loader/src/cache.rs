//! Local CUE module cache discovery, Go-compatible case escaping, and zip extraction.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{Cursor, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use rscue_core::{FileSystem, MemoryFileSystem};
use rustc_hash::FxHashMap;
use zip::ZipArchive;

use crate::error::LoaderError;
use crate::import_path::join_slash_subpath;
use crate::modload_error::TidyError;
use crate::module::go_quote;
use crate::registry::DownloadedModuleArchive;

/// A cached file path with its bytes.
type ExtractedEntry = (PathBuf, Vec<u8>);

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

/// Arguments for [`write_extracted_to_disk`].
pub struct CueCacheLayoutWriteExtractedToDiskArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `base_module` argument.
    pub base_module: &'a0 str,
    /// The `version` argument.
    pub version: &'a1 str,
    /// The `mod_file_bytes` argument.
    pub mod_file_bytes: &'a2 [u8],
    /// The `zip_bytes` argument.
    pub zip_bytes: &'a3 [u8],
}

/// Arguments for [`write_extracted_to_memory`].
pub struct CueCacheLayoutWriteExtractedToMemoryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    /// The `mem_fs` argument.
    pub mem_fs: &'a0 MemoryFileSystem,
    /// The `base_module` argument.
    pub base_module: &'a1 str,
    /// The `version` argument.
    pub version: &'a2 str,
    /// The `mod_file_bytes` argument.
    pub mod_file_bytes: &'a3 [u8],
    /// The `zip_bytes` argument.
    pub zip_bytes: &'a4 [u8],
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
    #[must_use]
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

    /// Discovers the cache directory, reporting Go's error when no default is available.
    ///
    /// # Errors
    ///
    /// Returns an error if from env fails.
    pub fn from_env() -> Result<Self, TidyError> {
        Self::discover_from_env().ok_or_else(|| {
            let reason = if cfg!(any(target_os = "macos", target_os = "ios")) {
                "$HOME is not defined"
            } else if cfg!(windows) {
                "%LocalAppData% is not defined"
            } else {
                "neither $XDG_CACHE_HOME nor $HOME are defined"
            };
            format!(
                "cannot determine system cache directory (consider setting $CUE_CACHE_DIR): {reason}"
            )
            .into()
        })
    }

    /// Checks that an existing cache root is a directory before contacting the registry.
    ///
    /// # Errors
    ///
    /// Returns an error if validate root fails.
    pub fn validate_root(&self, fs: &impl FileSystem) -> Result<(), TidyError> {
        if let Some(path) = self.mod_dir.parent()
            && fs.exists(path)
            && !fs.is_dir(path)
        {
            return Err(format!(
                "{} is not a directory",
                go_quote(&path.to_string_lossy(), '"')
            )
            .into());
        }
        Ok(())
    }

    /// Returns `<mod_dir>/extract`.
    #[must_use]
    pub fn extract_root(&self) -> PathBuf {
        self.mod_dir.join("extract")
    }

    /// Returns `<mod_dir>/download`.
    #[must_use]
    pub fn download_root(&self) -> PathBuf {
        self.mod_dir.join("download")
    }

    /// Returns the extracted module directory:
    /// `<mod_dir>/extract/<escaped_base_module>@<escaped_version>`.
    ///
    /// # Errors
    ///
    /// Returns an error if extract dir fails.
    pub fn extract_dir(&self, base_module: &str, version: &str) -> Result<PathBuf, LoaderError> {
        let esc_mod = escape_cue_path(base_module)?;
        let esc_ver = escape_cue_version(version)?;
        let leaf = format!("{esc_mod}@{esc_ver}");
        Ok(join_slash_subpath(&self.extract_root(), &leaf))
    }

    /// Returns `<mod_dir>/download/<escaped_base_module>/@v/<escaped_version>.<suffix>`.
    ///
    /// # Errors
    ///
    /// Returns an error if download file fails.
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
    ///
    /// # Errors
    ///
    /// Returns an error if find extracted fails.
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
        // An unreadable marker is an error, not a sign that extraction finished.
        if fs.try_exists(&partial)? {
            return Ok(None);
        }
        Ok(Some(dir))
    }

    /// Ensures `base_module@version` is extracted on disk, calling `download` only when neither
    /// the extracted directory nor a valid cached `.zip` exists. Mirrors Go `cue`'s
    /// `modcache.Fetch`:
    ///
    /// - `download/<module>/@v/<version>.lock` is held (an OS advisory lock, the same kind Go
    ///   `cue` takes) while downloading and extracting, so concurrent `rscue` and `cue`
    ///   processes never race; the cache is re-checked after acquiring it, and temporary files
    ///   left by crashed writers are swept.
    /// - A `.partial` marker exists while extracting; a directory left with one by a crashed
    ///   writer is removed and extracted again.
    /// - Extracted files and directories are made read-only (Unix permissions; on Windows only
    ///   files are protected); use [`remove_cache_dir`] to delete them.
    ///
    /// # Errors
    ///
    /// Returns an error if ensure extracted fails.
    pub fn ensure_extracted<D>(
        &self,
        base_module: &str,
        version: &str,
        download: D,
    ) -> Result<PathBuf, LoaderError>
    where
        D: FnOnce() -> Result<DownloadedModuleArchive, LoaderError>,
    {
        self.ensure_extracted_with(base_module, version, || {
            let archive = download()?;
            Ok((Some(archive.module_file_bytes), archive.zip_bytes))
        })
    }

    /// Ports Go's `modcache.Fetch`, downloading just the zip when locating a package.
    pub(crate) fn ensure_extracted_zip(
        &self,
        base_module: &str,
        version: &str,
        download: impl FnOnce() -> Result<Vec<u8>, LoaderError>,
    ) -> Result<PathBuf, LoaderError> {
        self.ensure_extracted_with(base_module, version, || Ok((None, download()?)))
    }

    fn ensure_extracted_with(
        &self,
        base_module: &str,
        version: &str,
        download: impl FnOnce() -> Result<(Option<Vec<u8>>, Vec<u8>), LoaderError>,
    ) -> Result<PathBuf, LoaderError> {
        let dir = self.extract_dir(base_module, version)?;
        let partial_path = self.download_file(base_module, version, "partial")?;
        if is_extracted(&dir, &partial_path)? {
            return Ok(dir);
        }
        let _lock = self.lock_version(base_module, version)?;
        if is_extracted(&dir, &partial_path)? {
            return Ok(dir);
        }

        let zip_path = self.download_file(base_module, version, "zip")?;
        let mod_path = self.download_file(base_module, version, "mod")?;
        // Safe under the lock: their writers are no longer active.
        sweep_temp_files(&[&zip_path, &mod_path], &dir);

        // Like Go, a cached `.zip` alone is enough; an unreadable one is downloaded again.
        let cached = std::fs::read(&zip_path)
            .ok()
            .and_then(|bytes| read_validated_zip_entries(&bytes).ok());
        let entries = if let Some(entries) = cached {
            entries
        } else {
            let (mod_bytes, zip_bytes) = download()?;
            // Validate before caching so a corrupt archive is never reused.
            let entries = read_validated_zip_entries(&zip_bytes)?;
            if let Some(mod_bytes) = mod_bytes {
                write_atomic(&mod_path, &mod_bytes)?;
            }
            write_atomic(&zip_path, &zip_bytes)?;
            entries
        };

        // Safe under the lock: anything at `dir` was left by a writer that is gone.
        remove_cache_dir(&dir).map_err(|e| cache_error(&dir, e))?;
        std::fs::write(&partial_path, b"").map_err(|e| cache_error(&partial_path, e))?;
        if let Err(err) = write_entries_to_disk(&dir, entries) {
            if remove_cache_dir(&dir).is_ok() {
                let _ = std::fs::remove_file(&partial_path);
            }
            return Err(err);
        }
        robust(|| std::fs::remove_file(&partial_path))
            .map_err(|e| cache_error(&partial_path, e))?;
        make_dirs_read_only(&dir);
        Ok(dir)
    }

    /// Ports Go's `modcache.fetchModFileData`: ensure the module file is cached
    /// independently of the source zip, under the same per-version lock.
    ///
    /// # Errors
    ///
    /// Returns an error if ensure mod file fails.
    pub fn ensure_mod_file(
        &self,
        base_module: &str,
        version: &str,
        download: impl FnOnce() -> Result<Vec<u8>, LoaderError>,
    ) -> Result<Vec<u8>, LoaderError> {
        let path = self.download_file(base_module, version, "mod")?;
        let read = || robust(|| std::fs::read(&path));
        if let Ok(bytes) = read() {
            return Ok(bytes);
        }
        let _lock = self.lock_version(base_module, version)?;
        if let Ok(bytes) = read() {
            return Ok(bytes);
        }
        let bytes = download()?;
        write_atomic(&path, &bytes)?;
        Ok(bytes)
    }

    /// Extracts an already downloaded module archive into the disk cache (see
    /// [`Self::ensure_extracted`]); the given bytes are unused if the version is already cached.
    ///
    /// # Errors
    ///
    /// Returns an error if write extracted to disk fails.
    pub fn write_extracted_to_disk(
        &self,
        CueCacheLayoutWriteExtractedToDiskArgs {
            base_module,
            version,
            mod_file_bytes,
            zip_bytes,
        }: CueCacheLayoutWriteExtractedToDiskArgs<'_, '_, '_, '_>,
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
        lock_file(&path).map_err(|e| cache_error(&path, e))
    }

    /// Extracts a downloaded module `.zip` archive directly into a [`MemoryFileSystem`]
    /// at `extract_dir(base_module, version)` (useful for hermetic tests).
    ///
    /// # Errors
    ///
    /// Returns an error if write extracted to memory fails.
    pub fn write_extracted_to_memory(
        &self,
        CueCacheLayoutWriteExtractedToMemoryArgs {
            mem_fs,
            base_module,
            version,
            mod_file_bytes,
            zip_bytes,
        }: CueCacheLayoutWriteExtractedToMemoryArgs<'_, '_, '_, '_, '_>,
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

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn cache_error(path: &Path, err: std::io::Error) -> LoaderError {
    LoaderError::CacheError {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

/// Whether `dir` is a completely extracted module (a directory with no `.partial` marker).
/// Errors other than "not found" are reported rather than treated as a cache miss.
fn is_extracted(dir: &Path, partial: &Path) -> Result<bool, LoaderError> {
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(cache_error(dir, e)),
    }
    // Like Go's `os.Stat` + `IsNotExist`: only "not found" means no marker.
    match partial.try_exists() {
        Ok(exists) => Ok(!exists),
        Err(e) => Err(cache_error(partial, e)),
    }
}

/// Best-effort removal of temporary files left by crashed writers: `<file>*.tmp` next to each
/// of `files` (rscue's and Go `cue`'s naming), and `<dir>.tmp-*` next to `extract_dir`.
fn sweep_temp_files(files: &[&Path], extract_dir: &Path) {
    let mut patterns: Vec<(&Path, String, &str)> = files
        .iter()
        .filter_map(|f| Some((f.parent()?, f.file_name()?.to_str()?.to_owned(), ".tmp")))
        .collect();
    if let (Some(parent), Some(leaf)) = (extract_dir.parent(), extract_dir.file_name()) {
        patterns.push((parent, format!("{}.tmp-", leaf.to_string_lossy()), ""));
    }
    for (parent, prefix, suffix) in patterns {
        let Ok(entries) = std::fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.len() > prefix.len() && name.starts_with(&prefix) && name.ends_with(suffix) {
                let _ = remove_cache_dir(&entry.path());
            }
        }
    }
}

/// Opens (creating, never truncating) and exclusively locks `path`, like Go's
/// `lockedfile.MutexAt(path).Lock()`. The lock is released when the file is dropped.
pub(crate) fn lock_file(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

/// How long Go `cue`'s `robustio` keeps retrying transient file errors.
const ROBUST_RETRY_TIMEOUT: Duration = Duration::from_secs(2);

/// Retries `op` with backoff while it fails with an error `is_transient` accepts, until `timeout`.
fn retry_transient_for<T>(
    timeout: Duration,
    is_transient: impl Fn(&std::io::Error) -> bool,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    // Like Go's `robustio`, the timeout counts from the first transient failure.
    let mut first_failure: Option<Instant> = None;
    let mut delay = Duration::from_millis(1);
    loop {
        match op() {
            Err(err) if is_transient(&err) => {
                let start = *first_failure.get_or_insert_with(Instant::now);
                if start.elapsed() + delay >= timeout {
                    return Err(err);
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// Runs a file operation like Go `cue`'s `robustio`: on Windows, a file briefly held open by
/// another process (a concurrent `cue`, an antivirus scanner) makes renames and removals fail
/// with errors that clear up by waiting.
pub(crate) fn robust<T>(op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    retry_transient_for(ROBUST_RETRY_TIMEOUT, is_ephemeral_error, op)
}

/// `ERROR_FILE_NOT_FOUND`, `ERROR_ACCESS_DENIED` and `ERROR_SHARING_VIOLATION` on Windows
/// (Go `robustio.isEphemeralError`); never on other platforms.
fn is_ephemeral_error(err: &std::io::Error) -> bool {
    cfg!(windows) && matches!(err.raw_os_error(), Some(2 | 5 | 32))
}

/// Writes via a process-unique temporary file and a rename, so readers never see partial data.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), LoaderError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cache_error(parent, e))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    if let Err(e) = std::fs::write(&tmp, data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(cache_error(&tmp, e));
    }
    robust(|| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        cache_error(path, e)
    })
}

/// Writes extracted entries as new, read-only files (Go `modzip.Unzip` creates them `0444`).
fn write_entries_to_disk(dir: &Path, entries: Vec<(PathBuf, Vec<u8>)>) -> Result<(), LoaderError> {
    std::fs::create_dir_all(dir).map_err(|e| cache_error(dir, e))?;
    for (rel_path, contents) in entries {
        let dest = dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| cache_error(parent, e))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| cache_error(&dest, e))?;
        file.write_all(&contents)
            .map_err(|e| cache_error(&dest, e))?;
        update_permissions(&dest, |mut perms| {
            perms.set_readonly(true);
            perms
        });
    }
    Ok(())
}

/// `root` and every entry under it as `(path, is_dir)`, parents before children; symlinks are
/// not followed.
fn walk_tree(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut out = vec![(root.to_path_buf(), true)];
    let mut next = 0;
    while next < out.len() {
        let (dir, is_dir) = out[next].clone();
        next += 1;
        if !is_dir {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            out.push((entry.path(), is_dir));
        }
    }
    out
}

/// Updates `path`'s permissions; symlinks are skipped, since `set_permissions` would change
/// their target, which may lie outside the cache.
fn update_permissions(path: &Path, f: impl FnOnce(Permissions) -> Permissions) {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_symlink()
    {
        let _ = std::fs::set_permissions(path, f(meta.permissions()));
    }
}

/// Best-effort removal of write permission from `dir` and its subdirectories, like Go `cue`.
fn make_dirs_read_only(dir: &Path) {
    let tree = walk_tree(dir);
    let directories = tree.iter().rev().filter(|(_, is_dir)| *is_dir);
    for (path, _) in directories {
        update_permissions(path, |mut perms| {
            perms.set_readonly(true);
            perms
        });
    }
}

/// Removes a file or directory written by the module cache (whose entries are read-only),
/// like Go `cue`'s `modcache.RemoveAll`. A missing path is not an error.
///
/// # Errors
///
/// Returns an error if remove cache dir fails.
pub fn remove_cache_dir(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        update_permissions(path, owner_writable);
        if is_directory_link(&meta) {
            return robust(|| std::fs::remove_dir(path));
        }
        return robust(|| std::fs::remove_file(path));
    }
    // Unix needs writable directories to delete their entries; Windows needs writable files.
    for (entry, is_dir) in walk_tree(path) {
        if is_dir || cfg!(not(unix)) {
            update_permissions(&entry, owner_writable);
        }
    }
    robust(|| std::fs::remove_dir_all(path))
}

/// A Windows directory symlink or junction, which only `remove_dir` can remove.
#[cfg(windows)]
fn is_directory_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    meta.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
fn is_directory_link(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn owner_writable(perms: Permissions) -> Permissions {
    use std::os::unix::fs::PermissionsExt;
    Permissions::from_mode(perms.mode() | 0o700)
}

#[cfg(not(unix))]
fn owner_writable(mut perms: Permissions) -> Permissions {
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    perms
}

/// Go `modzip`'s collision checker: rejects duplicate files, names equal under case folding,
/// and paths used as both a file and a directory (which would also break extraction).
#[derive(Default)]
pub(crate) struct CollisionChecker(FxHashMap<String, (String, bool)>);

/// The `IsDir` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IsDir {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Longest accepted module zip path, in bytes.
const MAX_PATH_BYTES: usize = 4096;
/// Most path components accepted in one module zip path.
const MAX_COMPONENTS: usize = 256;

impl CollisionChecker {
    pub(crate) fn check(&mut self, path: &str, is_dir: IsDir) -> Result<(), String> {
        let is_dir = matches!(is_dir, IsDir::Yes);
        // Each ancestor retains its full name and its folded key. Bound that work before
        // allocating any of them, including for directory entries that are never extracted.
        if path.len() > MAX_PATH_BYTES || path.split('/').count() > MAX_COMPONENTS {
            return Err("module zip path is too long or too deeply nested".to_owned());
        }
        self.check_entry(path, if is_dir { IsDir::Yes } else { IsDir::No })?;
        for (end, _) in path.rmatch_indices('/') {
            self.check_entry(&path[..end], IsDir::Yes)?;
        }
        Ok(())
    }

    fn check_entry(&mut self, path: &str, is_dir: IsDir) -> Result<(), String> {
        let is_dir = matches!(is_dir, IsDir::Yes);
        let folded = fold_case(path);
        match self.0.get(&folded) {
            Some((other, _)) if other != path => {
                return Err(format!(
                    "case-insensitive file name collision: {} and {}",
                    go_quote(other, '"'),
                    go_quote(path, '"')
                ));
            }
            Some((_, other_is_dir)) if *other_is_dir != is_dir => {
                return Err(format!(
                    "entry {} is both a file and a directory",
                    go_quote(path, '"')
                ));
            }
            Some(_) if !is_dir => {
                return Err(format!("multiple entries for file {}", go_quote(path, '"')));
            }
            Some(_) => {}
            None => {
                self.0.insert(folded, (path.to_owned(), is_dir));
            }
        }
        Ok(())
    }
}

/// Go `path.Clean(p) == p` for a relative slash path: non-empty, with no empty, `.` or `..`
/// elements.
pub(crate) fn is_clean_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|element| !element.is_empty() && element != "." && element != "..")
}

/// A key that is equal for names Go's `strToFold` (Unicode simple case folding) treats as equal:
/// each char is mapped through upper- then lowercase when both are single chars, which also
/// joins already-lowercase variants such as `ſ`/`s` and `ς`/`σ`. Checked against Go 1.27's
/// `unicode.SimpleFold` over every code point: the only differences are case pairs added in
/// Unicode versions newer than Go's tables, which this joins too (rejecting slightly more).
fn fold_case(s: &str) -> String {
    fn single_char(mut chars: impl Iterator<Item = char>) -> Option<char> {
        let first = chars.next()?;
        chars.next().is_none().then_some(first)
    }
    s.chars()
        .map(|c| {
            match c {
                // Go keeps dotless `ı` distinct from `i`.
                '\u{131}' => return c,
                // Pairs Go's SimpleFold joins that have no single-char case mapping.
                '\u{1FD3}' => return '\u{390}',
                '\u{1FE3}' => return '\u{3B0}',
                '\u{FB05}' => return '\u{FB06}',
                _ => {}
            }
            // Upper- then lowercase joins `ſ`/`s`, `ς`/`σ`; when the uppercase is several chars
            // (e.g. Greek `ᾀ` -> "ἈΙ"), lowercase alone still joins it with its titlecase `ᾈ`.
            single_char(c.to_uppercase())
                .and_then(|u| single_char(u.to_lowercase()))
                .or_else(|| single_char(c.to_lowercase()))
                .unwrap_or(c)
        })
        .collect()
}

/// Validates and reads all regular file entries from a CUE module zip archive.
///
/// # Errors
///
/// Returns an error if read validated zip entries fails.
pub fn read_validated_zip_entries(zip_bytes: &[u8]) -> Result<Vec<ExtractedEntry>, LoaderError> {
    const MAX_TOTAL_UNCOMPRESSED: u64 = 500 * 1024 * 1024;
    let mut archive = open_zip(zip_bytes).map_err(|e| LoaderError::ZipError {
        message: format!("invalid zip archive: {e}"),
    })?;

    let mut total_bytes: u64 = 0;
    let mut collisions = CollisionChecker::default();
    let mut out = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| LoaderError::ZipError {
            message: format!("failed to read zip entry #{i}: {e}"),
        })?;
        let raw_name = file
            .name()
            .map_err(|e| LoaderError::ZipError {
                message: format!("invalid zip entry name #{i}: {e}"),
            })?
            .into_owned();
        if raw_name.contains('\\') || raw_name.starts_with('/') {
            return Err(LoaderError::ZipError {
                message: format!("unsafe zip entry path '{raw_name}'"),
            });
        }
        // Like Go `modzip.CheckZip`: every entry, directories included, must be a clean path
        // and must not collide with another.
        let (name, is_dir) = match raw_name.strip_suffix('/') {
            Some(dir) => (dir, true),
            None => (raw_name.as_str(), file.is_dir()),
        };
        if !is_clean_path(name) {
            return Err(LoaderError::ZipError {
                message: format!("zip entry path '{raw_name}' is not clean"),
            });
        }
        collisions
            .check(name, if is_dir { IsDir::Yes } else { IsDir::No })
            .map_err(|message| LoaderError::ZipError { message })?;
        if is_dir {
            continue;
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
            && (mode & 0o170_000) == 0o120_000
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
        file.read_to_end(&mut buf)
            .map_err(|e| LoaderError::ZipError {
                message: format!("failed to decompress '{raw_name}': {e}"),
            })?;
        out.push((rel_path, buf));
    }
    Ok(out)
}

pub(crate) fn open_zip(bytes: &[u8]) -> zip::result::ZipResult<ZipArchive<Cursor<&[u8]>>> {
    ZipArchive::new(Cursor::new(bytes))
}

/// Escapes a CUE module path for the disk cache using Go `cue`'s `!`-lowercase rule.
///
/// # Errors
///
/// Returns an error if escape cue path fails.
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
///
/// # Errors
///
/// Returns an error if escape cue version fails.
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
    fn transient_errors_are_retried_until_success_or_timeout() {
        let transient = |e: &std::io::Error| e.kind() == ErrorKind::PermissionDenied;
        let denied = || std::io::Error::from(ErrorKind::PermissionDenied);

        let mut calls = 0;
        let result = retry_transient_for(Duration::from_secs(5), transient, || {
            calls += 1;
            if calls < 3 { Err(denied()) } else { Ok(calls) }
        });
        assert_eq!(result.unwrap(), 3);

        let mut calls = 0;
        let result: std::io::Result<()> =
            retry_transient_for(Duration::from_secs(5), transient, || {
                calls += 1;
                Err(std::io::Error::from(ErrorKind::NotFound))
            });
        assert_eq!(
            (result.unwrap_err().kind(), calls),
            (ErrorKind::NotFound, 1)
        );

        // The timeout counts from the first transient failure, not from the first attempt.
        let mut calls = 0;
        let result = retry_transient_for(Duration::from_millis(50), transient, || {
            calls += 1;
            if calls == 1 {
                std::thread::sleep(Duration::from_millis(80));
                Err(denied())
            } else {
                Ok(calls)
            }
        });
        assert_eq!(result.unwrap(), 2);

        let start = Instant::now();
        let result: std::io::Result<()> =
            retry_transient_for(Duration::from_millis(50), transient, || Err(denied()));
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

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
            .write_extracted_to_memory(CueCacheLayoutWriteExtractedToMemoryArgs {
                mem_fs: &mem,
                base_module: "example.com/pkg",
                version: "v0.1.0",
                mod_file_bytes: b"module: \"example.com/pkg@v0\"\n",
                zip_bytes: &buf,
            })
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
    fn rejects_excessive_zip_paths_before_collision_checks() {
        for name in [
            format!("{}x.cue", "a/".repeat(256)),
            "a/".repeat(20_000),
            format!("{}x.cue", "long-directory-name/".repeat(210)),
        ] {
            let mut buf = Vec::new();
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            zw.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zw.finish().unwrap();
            assert!(matches!(
                read_validated_zip_entries(&buf),
                Err(LoaderError::ZipError { .. })
            ));
        }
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
