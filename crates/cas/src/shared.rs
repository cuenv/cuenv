//! Files that are the store's own, under another name.
//!
//! Staging a directory for a task by giving each of its files a second name
//! (a hard link) costs a fraction of copying and verifying it. The price is
//! that the file and the blob are one, so a task that writes to one writes the
//! other, and the store would then hold bytes that are not what their digest
//! says. Blobs are read-only, which stops a writer who is not the owner. A
//! writer who is, because it is the owner, root, or chmods first, is found
//! here: a file that shared its blob and no longer has its size and
//! modification time has been written through, and its blob is evicted.

use crate::cas::Cas;
use crate::digest::Digest;
use crate::error::Result;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A file staged as a second name for a blob, and what it looked like then.
#[derive(Debug, Clone)]
pub struct SharedFile {
    /// Where it was staged, below the root the caller names when it checks.
    pub path: PathBuf,
    /// The blob it shares.
    pub digest: Digest,
    size: u64,
    modified: Option<SystemTime>,
    inode: u64,
}

impl SharedFile {
    /// Note the file at `path`, just staged as a second name for `digest`.
    pub(crate) fn note(path: PathBuf, absolute: &Path, digest: &Digest) -> Result<Self> {
        let metadata = std::fs::symlink_metadata(absolute)
            .map_err(|e| crate::error::Error::io(e, absolute, "metadata"))?;
        Ok(Self {
            path,
            digest: digest.clone(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
            inode: inode(&metadata),
        })
    }

    /// The same file, named below `prefix` instead of where it was staged
    /// from: a tree staged at `prefix` of a larger root.
    #[must_use]
    pub fn under(mut self, prefix: &Path) -> Self {
        self.path = prefix.join(&self.path);
        self
    }

    /// Whether the file at `root.join(path)` is still the blob it was.
    ///
    /// A file that is gone or was replaced by another is not a problem for
    /// the store: the blob was not touched.
    fn is_intact(&self, root: &Path) -> bool {
        match std::fs::symlink_metadata(root.join(&self.path)) {
            Ok(metadata) if inode(&metadata) == self.inode => {
                metadata.len() == self.size && metadata.modified().ok() == self.modified
            }
            _ => true,
        }
    }
}

#[cfg(unix)]
fn inode(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.ino()
}

#[cfg(not(unix))]
fn inode(_metadata: &std::fs::Metadata) -> u64 {
    0
}

/// Check the files staged under `root` and evict the blob of each that was
/// written through. Returns those files, which a caller reports.
///
/// # Errors
///
/// Returns an error if a damaged blob cannot be removed.
pub async fn sweep(cas: &dyn Cas, root: &Path, shared: &[SharedFile]) -> Result<Vec<PathBuf>> {
    let mut damaged = Vec::new();
    for file in shared.iter().filter(|file| !file.is_intact(root)) {
        cas.evict(&file.digest).await?;
        damaged.push(file.path.clone());
    }
    Ok(damaged)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::cas::LocalCas;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    async fn shared_in(cas: &LocalCas, root: &Path, content: &[u8]) -> (Digest, SharedFile) {
        let digest = cas.put_bytes(content).await.unwrap();
        let destination = root.join("staged");
        let staged = cas.stage_file(&digest, &destination).await.unwrap();
        assert_eq!(staged, crate::cas::Staged::Linked);
        let file = SharedFile::note(PathBuf::from("staged"), &destination, &digest).unwrap();
        (digest, file)
    }

    #[tokio::test]
    async fn a_file_nothing_wrote_to_is_intact() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let (_, file) = shared_in(&cas, root.path(), b"content").await;

        assert_eq!(
            sweep(&cas, root.path(), &[file]).await.unwrap(),
            Vec::<PathBuf>::new()
        );
    }

    #[tokio::test]
    async fn a_blob_is_read_only_and_its_copy_is_not() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let (digest, _) = shared_in(&cas, root.path(), b"content").await;

        let mode = fs::metadata(cas.blob_path(&digest).unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o222, 0, "a blob is read-only, mode {mode:o}");

        cas.get_to_file(&digest, &root.path().join("copy"))
            .await
            .unwrap();
        let mode = fs::metadata(root.path().join("copy"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o200, 0o200, "a copy can be written, mode {mode:o}");
    }

    #[tokio::test]
    async fn a_write_through_the_second_name_evicts_the_blob() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let (digest, file) = shared_in(&cas, root.path(), b"content").await;

        // The owner (or root) can still write: make it so and do it.
        fs::set_permissions(
            root.path().join("staged"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        fs::write(root.path().join("staged"), b"changed!!").unwrap();

        let damaged = sweep(&cas, root.path(), &[file]).await.unwrap();
        assert_eq!(damaged, [PathBuf::from("staged")]);
        assert!(!cas.blob_path(&digest).unwrap().exists());
    }

    #[tokio::test]
    async fn a_file_replaced_by_another_leaves_the_blob_alone() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let (digest, file) = shared_in(&cas, root.path(), b"content").await;

        fs::remove_file(root.path().join("staged")).unwrap();
        fs::write(root.path().join("staged"), b"new file").unwrap();

        assert_eq!(
            sweep(&cas, root.path(), &[file]).await.unwrap(),
            Vec::<PathBuf>::new()
        );
        assert!(cas.blob_path(&digest).unwrap().exists());
    }

    #[tokio::test]
    async fn a_blob_written_through_is_not_staged_again() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let (digest, _) = shared_in(&cas, root.path(), b"content").await;

        // A task writes through its staged file, and before its sweep runs
        // another task is staged from the same blob.
        let staged = root.path().join("staged");
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&staged, b"changed").unwrap();

        let second = cas.stage_file(&digest, &root.path().join("second")).await;
        assert!(second.is_err(), "damaged bytes were handed out: {second:?}");
        assert!(!root.path().join("second").exists());
    }

    #[tokio::test]
    async fn a_blob_stored_before_blobs_were_sealed_is_checked_then_shared() {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let cas = LocalCas::open(store.path()).unwrap().without_reflinks();
        let digest = cas.put_bytes(b"old").await.unwrap();
        let blob = cas.blob_path(&digest).unwrap();
        // As an older version left it: writable, with an ordinary time.
        fs::set_permissions(&blob, fs::Permissions::from_mode(0o644)).unwrap();
        fs::File::open(&blob)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();

        let staged = cas
            .stage_file(&digest, &root.path().join("staged"))
            .await
            .unwrap();
        assert_eq!(staged, crate::cas::Staged::Linked);
        assert_eq!(fs::metadata(&blob).unwrap().permissions().mode() & 0o222, 0);

        // Damaged the same way, it is refused instead.
        let other = cas.put_bytes(b"older").await.unwrap();
        let other_blob = cas.blob_path(&other).unwrap();
        crate::cas::tests_support::overwrite(&other_blob, b"damaged");
        let refused = cas.stage_file(&other, &root.path().join("other")).await;
        assert!(refused.is_err());
    }
}
