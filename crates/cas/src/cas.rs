//! [`Cas`] trait and local on-disk implementation.

use crate::clone_refusals::CloneRefusals;
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::maintenance::CacheUseGuard;
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tracing::trace;

/// How [`Cas::stage_file`] put a blob at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staged {
    /// The file is a copy of the blob, verified, and the caller's to change.
    Copied,
    /// The file is the store's own, under another name. Writing to it writes
    /// the blob.
    Linked,
}

/// What marks a blob as untouched since it was verified.
///
/// A file staged as a second name for a blob is the blob: a write to it is a
/// write to the store. The blob is therefore read-only, which stops anyone
/// but its owner, and carries a modification time whose nanoseconds are
/// [`Seal::NANOS`], which no write leaves behind: a write sets the time to
/// when it happened. The seconds are the time of sealing, so that the grace
/// window of [`crate::maintenance`] still means what it says. Checking a seal
/// is one `stat`; a blob without one is hashed before it is shared.
#[cfg(unix)]
struct Seal;

#[cfg(unix)]
impl Seal {
    /// The nanoseconds of the modification time of a sealed blob.
    const NANOS: u32 = 777_777_777;

    fn time() -> std::time::SystemTime {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        std::time::UNIX_EPOCH + std::time::Duration::new(now.as_secs(), Self::NANOS)
    }

    /// Whether `path` is read-only and carries the seal's time.
    fn holds(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        metadata.permissions().mode() & 0o222 == 0
            && metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|since| since.subsec_nanos() == Self::NANOS)
    }

    /// Seal the blob at `path`, which has been checked.
    fn apply(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))?;
        fs::File::open(path)?.set_modified(Self::time())
    }

    /// Seal a file as it is written.
    fn apply_to(file: &fs::File) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        file.set_modified(Self::time())?;
        file.set_permissions(fs::Permissions::from_mode(0o444))
    }
}

/// A content-addressed blob store.
///
/// Implementations must be safe to use from multiple threads concurrently.
///
/// The methods are `async` because a store may be remote. A local store
/// satisfies them without ever yielding; a gRPC-backed one could not be
/// expressed at all if they were synchronous, short of blocking an executor
/// worker thread on network I/O and serializing the task graph behind it.
#[async_trait]
pub trait Cas: Send + Sync {
    /// True if the store holds a blob with `digest`.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying storage cannot be queried.
    async fn contains(&self, digest: &Digest) -> Result<bool>;

    /// Load the blob at `digest` into memory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] if the digest is not present, or an
    /// I/O error if the blob cannot be read.
    async fn get(&self, digest: &Digest) -> Result<Vec<u8>>;

    /// Copy the blob at `digest` to `destination`. The parent directory must
    /// already exist.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] if the digest is not present, or an
    /// I/O error if the copy/link fails.
    async fn get_to_file(&self, digest: &Digest, destination: &Path) -> Result<()>;

    /// Put the blob at `digest` at `destination`, sharing the store's own
    /// file when the store can and copying it otherwise. The parent directory
    /// need not exist.
    ///
    /// A shared file is not verified, which is what makes sharing cheap: the
    /// caller owns the check that nothing wrote through it afterwards (see
    /// [`Cas::evict`]). A file that must be changed after staging, or given a
    /// mode of its own, has to be copied: use [`Cas::get_to_file`].
    ///
    /// # Errors
    ///
    /// As for [`Cas::get_to_file`].
    async fn stage_file(&self, digest: &Digest, destination: &Path) -> Result<Staged> {
        self.get_to_file(digest, destination).await?;
        Ok(Staged::Copied)
    }

    /// Remove the blob at `digest` from the store, because a file that shared
    /// it was written through and no longer holds what the digest names. A
    /// blob that is not there is not an error, and a store that never shares
    /// files has nothing to do.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the blob exists and cannot be removed.
    async fn evict(&self, _digest: &Digest) -> Result<()> {
        Ok(())
    }

    /// Store `bytes` and return its digest.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the blob cannot be written to the store.
    async fn put_bytes(&self, bytes: &[u8]) -> Result<Digest>;

    /// Stream a file into the store and return its digest. The source file
    /// is read but not modified.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the source cannot be read or the blob
    /// cannot be written to the store.
    async fn put_file(&self, source: &Path) -> Result<Digest>;

    /// Store `bytes` even when the store reports that it already holds
    /// their digest.
    ///
    /// A store that answers "present" from its index alone, as a REAPI
    /// server's `FindMissingBlobs` does, can hold bytes that no longer hash
    /// to their digest. A verifying read detects that; this is how the
    /// caller then replaces them. The default is [`Cas::put_bytes`], which is
    /// right for a store that verifies a blob before skipping a write, as
    /// [`LocalCas`] does.
    ///
    /// # Errors
    ///
    /// As for [`Cas::put_bytes`].
    async fn replace_bytes(&self, bytes: &[u8]) -> Result<Digest> {
        self.put_bytes(bytes).await
    }

    /// Stream a file into the store even when the store reports that it
    /// already holds its digest. See [`Cas::replace_bytes`].
    ///
    /// # Errors
    ///
    /// As for [`Cas::put_file`].
    async fn replace_file(&self, source: &Path) -> Result<Digest> {
        self.put_file(source).await
    }
}

/// A blob store rooted at a local directory.
///
/// Layout:
///
/// ```text
/// root/
///   cas/sha256/<ab>/<cdef...>    blob files (name = rest of hex digest)
///   tmp/                          staging area for atomic writes
/// ```
#[derive(Debug, Clone)]
pub struct LocalCas {
    root: PathBuf,
    coordinated_reads: bool,
    /// Whether a file may be cloned from a blob where the file system can.
    reflinks: bool,
    /// The device pairs known not to clone, so a tree restored onto one is
    /// copied without asking each file.
    refusals: CloneRefusals,
}

impl LocalCas {
    /// Open or create a local CAS rooted at `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if the required directories cannot be created.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let cas_dir = root.join("cas").join("sha256");
        let tmp_dir = root.join("tmp");
        fs::create_dir_all(&cas_dir).map_err(|e| Error::io(e, &cas_dir, "create_dir_all"))?;
        fs::create_dir_all(&tmp_dir).map_err(|e| Error::io(e, &tmp_dir, "create_dir_all"))?;
        Ok(Self {
            root,
            coordinated_reads: true,
            reflinks: true,
            refusals: CloneRefusals::default(),
        })
    }

    /// The same store, never cloning a file from a blob. Staging then shares
    /// the blob by hard link, or copies it, on every file system, which is
    /// what a test of either needs to see.
    #[must_use]
    pub fn without_reflinks(mut self) -> Self {
        self.reflinks = false;
        self
    }

    /// Read CAS data on behalf of maintenance, which coordinates its own locking.
    pub(crate) fn for_inspection(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            coordinated_reads: false,
            reflinks: false,
            refusals: CloneRefusals::default(),
        }
    }

    fn lock_for_read(&self) -> Result<Option<CacheUseGuard>> {
        self.coordinated_reads
            .then(|| CacheUseGuard::acquire(&self.root))
            .transpose()
    }

    /// Root directory of this store.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Compute the on-disk path for `digest`.
    ///
    /// # Errors
    ///
    /// Returns an error when an untrusted digest is not canonical SHA-256.
    pub fn blob_path(&self, digest: &Digest) -> Result<PathBuf> {
        digest.validate()?;
        let (prefix, rest) = digest.hash.split_at(2);
        Ok(self.root.join("cas").join("sha256").join(prefix).join(rest))
    }

    fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn verify_bytes(digest: &Digest, bytes: &[u8]) -> Result<()> {
        let actual = Digest::of_bytes(bytes);
        if &actual != digest {
            return Err(Error::digest_mismatch(
                digest.to_resource(),
                actual.to_resource(),
            ));
        }
        Ok(())
    }

    fn verify_file(path: &Path, digest: &Digest) -> Result<()> {
        let mut file = fs::File::open(path).map_err(|e| Error::io(e, path, "open"))?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut buffer: Box<[u8]> = vec![0u8; 64 * 1024].into_boxed_slice();

        loop {
            let count = file
                .read(&mut buffer)
                .map_err(|e| Error::io(e, path, "read"))?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
            size += count as u64;
        }

        let actual = Digest {
            hash: hex::encode(hasher.finalize()),
            size_bytes: size,
        };
        if &actual != digest {
            return Err(Error::digest_mismatch(
                digest.to_resource(),
                actual.to_resource(),
            ));
        }
        Ok(())
    }

    /// Whether `dst` already contains the bytes named by `digest`.
    ///
    /// A corrupt blob must not become permanent merely because its pathname
    /// exists: a later write of the correct content should repair it.
    fn contains_valid_blob(dst: &Path, digest: &Digest) -> Result<bool> {
        match Self::verify_file(dst, digest) {
            Ok(()) => Ok(true),
            Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(Error::DigestMismatch { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Whether the blob at `blob` is known to hold what `digest` names: it is
    /// sealed (see [`Seal`]), or it has just been read and sealed. One that is
    /// neither, because it was stored before blobs were sealed or because
    /// something wrote to it, is hashed first, so a task staged while another
    /// has written through a shared file gets the bytes the digest names or an
    /// error, never the damaged ones. `Ok(false)` when it cannot be sealed,
    /// and so cannot be trusted without reading it again.
    ///
    /// # Errors
    ///
    /// Returns a digest mismatch if the blob does not hold what its name says.
    #[cfg(unix)]
    fn trusted(blob: &Path, digest: &Digest) -> Result<bool> {
        if Seal::holds(blob) {
            return Ok(true);
        }
        Self::verify_file(blob, digest)?;
        Ok(Seal::apply(blob).is_ok())
    }

    #[cfg(not(unix))]
    fn trusted(_blob: &Path, _digest: &Digest) -> Result<bool> {
        Ok(false)
    }

    /// Whether a clone of `blob` into `destination` is worth trying: cloning
    /// is on, and the file system has not refused it before.
    fn may_clone(&self, blob: &Path, destination: &Path) -> bool {
        self.reflinks && !self.refusals.refused(blob, destination)
    }

    /// Give `destination` a copy of `blob` that shares its blocks, where the
    /// file system can (a reflink, on btrfs and xfs; `clonefile`, on APFS), and
    /// say whether it did. The copy is its own file: writing to it leaves the
    /// blob alone. When it did not, nothing was left at `destination`, and a
    /// file system that cannot is remembered, so the next file is not asked.
    fn clone_file(&self, blob: &Path, destination: &Path) -> bool {
        match Self::clone_blocks(blob, destination) {
            Ok(()) => true,
            Err(error) => {
                self.refusals.note(blob, destination, &error);
                false
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn clone_blocks(blob: &Path, destination: &Path) -> io::Result<()> {
        let source = fs::File::open(blob)?;
        let target = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        if let Err(errno) = rustix::fs::ioctl_ficlone(&target, &source) {
            drop(target);
            let _ = fs::remove_file(destination);
            return Err(errno.into());
        }
        Ok(())
    }

    /// `clonefile` on APFS: the destination must not exist, and a failure
    /// leaves nothing behind.
    #[cfg(target_os = "macos")]
    fn clone_blocks(blob: &Path, destination: &Path) -> io::Result<()> {
        let source = fs::File::open(blob)?;
        rustix::fs::fclonefileat(
            &source,
            rustix::fs::CWD,
            destination,
            rustix::fs::CloneFlags::empty(),
        )?;
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn clone_blocks(_blob: &Path, _destination: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Give `destination` a second name for the blob at `blob`, which nothing
    /// but its owner may write to. `false` when the file system will not.
    fn share(blob: &Path, destination: &Path) -> bool {
        fs::hard_link(blob, destination).is_ok()
    }

    /// Blobs are stored read-only; a copy of one is the caller's to change.
    #[cfg(unix)]
    fn make_writable(path: &Path) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| Error::io(e, path, "set_permissions"))
    }

    #[cfg(not(unix))]
    fn make_writable(_path: &Path) -> Result<()> {
        Ok(())
    }

    /// Atomically persist `src` into `dst`.
    ///
    /// `NamedTempFile::persist` uses replacement semantics on Windows as well
    /// as Unix. Removing a corrupt destination before rename creates a window
    /// where readers observe a missing blob and lets concurrent repair writers
    /// delete one another's winner.
    fn install(src: tempfile::NamedTempFile, dst: &Path, digest: &Digest) -> Result<()> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(e, parent, "create_dir_all"))?;
        }
        #[cfg(unix)]
        Seal::apply_to(src.as_file()).map_err(|e| Error::io(e, src.path(), "seal"))?;
        match src.persist(dst) {
            Ok(_) => Ok(()),
            Err(error) => {
                if Self::contains_valid_blob(dst, digest)? {
                    return Ok(());
                }
                Err(Error::io(error.error, dst, "persist"))
            }
        }
    }
}

#[async_trait]
impl Cas for LocalCas {
    async fn contains(&self, digest: &Digest) -> Result<bool> {
        let _lock = self.lock_for_read()?;
        Self::contains_valid_blob(&self.blob_path(digest)?, digest)
    }

    async fn get(&self, digest: &Digest) -> Result<Vec<u8>> {
        let _lock = self.lock_for_read()?;
        let path = self.blob_path(digest)?;
        match fs::read(&path) {
            Ok(bytes) => {
                Self::verify_bytes(digest, &bytes)?;
                Ok(bytes)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(Error::not_found(digest.hash.clone()))
            }
            Err(e) => Err(Error::io(e, &path, "read")),
        }
    }

    async fn get_to_file(&self, digest: &Digest, destination: &Path) -> Result<()> {
        let _lock = self.lock_for_read()?;
        let src = self.blob_path(digest)?;
        if !src.exists() {
            return Err(Error::not_found(digest.hash.clone()));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(e, parent, "create_dir_all"))?;
        }
        if self.may_clone(&src, destination)
            && Self::trusted(&src, digest)?
            && self.clone_file(&src, destination)
        {
            return Self::make_writable(destination);
        }
        fs::copy(&src, destination).map_err(|e| Error::io(e, destination, "copy"))?;
        Self::make_writable(destination)?;
        Self::verify_file(destination, digest)
    }

    async fn stage_file(&self, digest: &Digest, destination: &Path) -> Result<Staged> {
        let _lock = self.lock_for_read()?;
        let src = self.blob_path(digest)?;
        let metadata = match fs::metadata(&src) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::not_found(digest.hash.clone()));
            }
            Err(e) => return Err(Error::io(e, &src, "metadata")),
        };
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(e, parent, "create_dir_all"))?;
        }
        // A blob whose size is not its digest's is not shared: the copy below
        // reads it and says what is wrong.
        if metadata.len() == digest.size_bytes && Self::trusted(&src, digest)? {
            if self.may_clone(&src, destination) && self.clone_file(&src, destination) {
                Self::make_writable(destination)?;
                return Ok(Staged::Copied);
            }
            if Self::share(&src, destination) {
                return Ok(Staged::Linked);
            }
        }
        fs::copy(&src, destination).map_err(|e| Error::io(e, destination, "copy"))?;
        Self::make_writable(destination)?;
        Self::verify_file(destination, digest)?;
        Ok(Staged::Copied)
    }

    async fn evict(&self, digest: &Digest) -> Result<()> {
        let _lock = CacheUseGuard::acquire(&self.root)?;
        let path = self.blob_path(digest)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io(e, &path, "remove_file")),
        }
    }

    async fn put_bytes(&self, bytes: &[u8]) -> Result<Digest> {
        let _lock = CacheUseGuard::acquire(&self.root)?;
        let digest = Digest::of_bytes(bytes);
        let dst = self.blob_path(&digest)?;
        if Self::contains_valid_blob(&dst, &digest)? {
            trace!(digest = %digest, "CAS put_bytes: already present");
            return Ok(digest);
        }
        let tmp_dir = self.tmp_dir();
        let mut tmp = tempfile::NamedTempFile::new_in(&tmp_dir)
            .map_err(|e| Error::io(e, &tmp_dir, "tempfile"))?;
        tmp.write_all(bytes)
            .map_err(|e| Error::io(e, tmp.path(), "write"))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| Error::io(e, tmp.path(), "fsync"))?;
        Self::install(tmp, &dst, &digest)?;
        trace!(digest = %digest, "CAS put_bytes: installed");
        Ok(digest)
    }

    async fn put_file(&self, source: &Path) -> Result<Digest> {
        let _lock = CacheUseGuard::acquire(&self.root)?;
        // Hash the exact bytes copied into the temporary file. Hashing the
        // source and then copying it in a second pass permits a concurrent
        // writer to install different bytes under the first pass's digest.
        let mut file = fs::File::open(source).map_err(|e| Error::io(e, source, "open"))?;
        let tmp_dir = self.tmp_dir();
        let mut tmp = tempfile::NamedTempFile::new_in(&tmp_dir)
            .map_err(|e| Error::io(e, &tmp_dir, "tempfile"))?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut buf: Box<[u8]> = vec![0u8; 64 * 1024].into_boxed_slice();
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| Error::io(e, source, "read"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            tmp.write_all(&buf[..n])
                .map_err(|e| Error::io(e, tmp.path(), "write"))?;
            size += n as u64;
        }
        let digest = Digest {
            hash: hex::encode(hasher.finalize()),
            size_bytes: size,
        };
        let dst = self.blob_path(&digest)?;
        if Self::contains_valid_blob(&dst, &digest)? {
            trace!(digest = %digest, source = %source.display(), "CAS put_file: already present");
            return Ok(digest);
        }

        tmp.as_file()
            .sync_all()
            .map_err(|e| Error::io(e, tmp.path(), "fsync"))?;
        Self::install(tmp, &dst, &digest)?;
        trace!(digest = %digest, "CAS put_file: copied");
        Ok(digest)
    }
}

/// What tests that damage a blob on purpose share.
#[cfg(test)]
pub mod tests_support {
    use std::path::Path;

    /// Replace the bytes of a blob, which is read-only, the way a stray writer
    /// that owns it would.
    pub fn overwrite(path: &Path, bytes: &[u8]) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn cloning_a_blob_makes_an_independent_file_or_leaves_nothing() {
        use std::os::unix::fs::MetadataExt;
        let store = tempfile::TempDir::new().unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let cas = super::LocalCas::open(store.path()).unwrap();
        let digest = super::Cas::put_bytes(&cas, b"blocks").await.unwrap();
        let blob = cas.blob_path(&digest).unwrap();
        let clone = out.path().join("clone");

        if super::LocalCas::clone_blocks(&blob, &clone).is_ok() {
            assert_eq!(std::fs::read(&clone).unwrap(), b"blocks");
            assert_ne!(
                std::fs::metadata(&clone).unwrap().ino(),
                std::fs::metadata(&blob).unwrap().ino(),
                "a clone is a file of its own"
            );
        } else {
            assert!(!clone.exists(), "a failed clone leaves nothing behind");
        }
    }

    /// On a file system that can clone (`CUENV_REFLINK_DIR` names a directory
    /// on one: CI mounts xfs on a loop device), a clone must succeed, be a
    /// file of its own, and leave the blob alone when written to. Without the
    /// variable there is nothing to check here.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_reflink_file_system_clones_a_blob_into_a_file_of_its_own() {
        use std::os::unix::fs::MetadataExt;
        let Some(dir) = std::env::var_os("CUENV_REFLINK_DIR") else {
            return;
        };
        let dir = tempfile::TempDir::new_in(dir).unwrap();
        let cas = super::LocalCas::open(dir.path().join("store")).unwrap();
        let digest = super::Cas::put_bytes(&cas, &vec![7_u8; 1 << 20])
            .await
            .unwrap();
        let blob = cas.blob_path(&digest).unwrap();

        let staged = dir.path().join("staged");
        let how = super::Cas::stage_file(&cas, &digest, &staged)
            .await
            .unwrap();
        assert_eq!(how, super::Staged::Copied);
        assert_ne!(
            std::fs::metadata(&staged).unwrap().ino(),
            std::fs::metadata(&blob).unwrap().ino()
        );
        // Not just a copy: the blocks are shared, so cloning cost no I/O.
        let clone = dir.path().join("clone");
        assert!(
            super::LocalCas::clone_blocks(&blob, &clone).is_ok(),
            "the file system refused to clone"
        );
        std::fs::write(&clone, b"changed").unwrap();
        assert_eq!(std::fs::read(&blob).unwrap().len(), 1 << 20);
        assert!(super::Cas::get(&cas, &digest).await.is_ok());
    }

    #[tokio::test]
    async fn a_pair_of_devices_that_refused_is_not_asked_again() {
        let store = tempfile::TempDir::new().unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let cas = super::LocalCas::open(store.path()).unwrap();
        let digest = super::Cas::put_bytes(&cas, b"refused").await.unwrap();
        let blob = cas.blob_path(&digest).unwrap();
        let destination = out.path().join("file");
        assert!(cas.may_clone(&blob, &destination));

        cas.refusals.note(
            &blob,
            &destination,
            &std::io::Error::from(std::io::ErrorKind::Unsupported),
        );

        assert!(!cas.may_clone(&blob, &destination));
        // The restore is a plain copy, with the same bytes.
        super::Cas::get_to_file(&cas, &digest, &destination)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"refused");
    }

    #[tokio::test]
    async fn staging_yields_the_blob_whatever_the_file_system_can_do() {
        let store = tempfile::TempDir::new().unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let cas = super::LocalCas::open(store.path()).unwrap();
        let digest = super::Cas::put_bytes(&cas, b"same").await.unwrap();
        let staged = out.path().join("staged");
        super::Cas::stage_file(&cas, &digest, &staged)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"same");
    }

    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn put_and_get_bytes() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"hello cas").await.unwrap();
        assert!(cas.contains(&digest).await.unwrap());
        assert_eq!(cas.get(&digest).await.unwrap(), b"hello cas");
    }

    #[tokio::test]
    async fn put_bytes_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let a = cas.put_bytes(b"same").await.unwrap();
        let b = cas.put_bytes(b"same").await.unwrap();
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn put_file_matches_put_bytes() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let src = tmp.path().join("src.txt");
        fs::write(&src, b"from disk").unwrap();
        let d_file = cas.put_file(&src).await.unwrap();
        let d_bytes = Digest::of_bytes(b"from disk");
        assert_eq!(d_file, d_bytes);
        assert!(cas.contains(&d_file).await.unwrap());
    }

    #[tokio::test]
    async fn get_to_file_materializes_content() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"materialize me").await.unwrap();
        let dst = tmp.path().join("out/file.bin");
        cas.get_to_file(&digest, &dst).await.unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"materialize me");
    }

    #[tokio::test]
    async fn get_detects_corrupted_blob() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"immutable").await.unwrap();
        super::tests_support::overwrite(&cas.blob_path(&digest).unwrap(), b"mutated");

        assert!(!cas.contains(&digest).await.unwrap());
        let err = cas.get(&digest).await.unwrap_err();
        assert!(matches!(err, Error::DigestMismatch { .. }));
    }

    #[tokio::test]
    async fn putting_known_content_repairs_a_corrupted_blob() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"immutable").await.unwrap();
        super::tests_support::overwrite(&cas.blob_path(&digest).unwrap(), b"mutated");

        assert_eq!(cas.put_bytes(b"immutable").await.unwrap(), digest);
        assert_eq!(cas.get(&digest).await.unwrap(), b"immutable");
    }

    #[tokio::test]
    async fn mutating_materialized_file_does_not_corrupt_cas_blob() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"original").await.unwrap();
        let dst = tmp.path().join("out/file.bin");

        cas.get_to_file(&digest, &dst).await.unwrap();
        fs::write(&dst, b"modified").unwrap();

        assert_eq!(cas.get(&digest).await.unwrap(), b"original");
    }

    #[tokio::test]
    async fn mutating_source_after_put_file_does_not_corrupt_cas_blob() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let src = tmp.path().join("src.txt");
        fs::write(&src, b"from disk").unwrap();

        let digest = cas.put_file(&src).await.unwrap();
        fs::write(&src, b"changed later").unwrap();

        assert_eq!(cas.get(&digest).await.unwrap(), b"from disk");
    }

    #[tokio::test]
    async fn get_missing_returns_not_found() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let bogus = Digest::of_bytes(b"never written");
        let err = cas.get(&bogus).await.unwrap_err();
        assert!(matches!(err, Error::NotFound { .. }));
    }

    #[tokio::test]
    async fn contains_reflects_state() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let d = Digest::of_bytes(b"x");
        assert!(!cas.contains(&d).await.unwrap());
        cas.put_bytes(b"x").await.unwrap();
        assert!(cas.contains(&d).await.unwrap());
    }

    #[tokio::test]
    async fn malformed_digest_is_rejected_without_building_a_path() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let malformed = Digest {
            hash: "../escape".to_string(),
            size_bytes: 0,
        };

        assert!(cas.contains(&malformed).await.is_err());
        assert!(cas.get(&malformed).await.is_err());
    }
}
