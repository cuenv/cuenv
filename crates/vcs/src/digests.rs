//! A memory of the digests of files that have not changed.
//!
//! Resolving a task's inputs reads every byte of every input. The inputs of
//! one run overlap heavily: a dozen tasks of a workspace name the same
//! installed packages, and each used to read and hash them again. A digest is
//! reused when the file's identity and every timestamp the file system keeps
//! are what they were when it was read, which is the test git and Bazel make
//! before trusting a file.
//!
//! A file touched within [`SETTLE`] of being read is not remembered: a write
//! in the same tick of the file system's clock would not show in its
//! timestamps, which is the "racily clean" case of git's index.

use std::collections::HashMap;
use std::fs::Metadata;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// How long a file must have been untouched before its digest is trusted
/// on its timestamps alone.
const SETTLE: Duration = Duration::from_secs(2);

/// What a file's identity and timestamps were when it was hashed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// A file's digest, with the stamp it was taken under.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remembered {
    stamp: Stamp,
    sha256: String,
}

type Memory = Mutex<HashMap<(u64, u64), Remembered>>;

fn memory() -> &'static Memory {
    static MEMORY: OnceLock<Memory> = OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(unix)]
fn stamp(metadata: &Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt;

    Stamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.size(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    }
}

/// The digest remembered for the file `metadata` describes, if it is the
/// file that was hashed and has not been touched since.
#[cfg(unix)]
pub fn recall(metadata: &Metadata) -> Option<String> {
    let stamp = stamp(metadata);
    let memory = memory().lock().ok()?;
    let remembered = memory.get(&(stamp.device, stamp.inode))?;
    (remembered.stamp == stamp).then(|| remembered.sha256.clone())
}

/// Nothing is remembered where a file's identity and change time cannot be
/// read.
#[cfg(not(unix))]
pub const fn recall(_metadata: &Metadata) -> Option<String> {
    None
}

/// One read of a file: what it was like before and after, and when it began.
pub struct Read<'read> {
    /// The file's metadata taken before the read.
    pub before: &'read Metadata,
    /// The file's metadata taken once it was read.
    pub after: &'read Metadata,
    /// When the read began.
    pub at: SystemTime,
}

/// Remember `sha256` for the file `read` was of, provided it shows the file
/// unchanged by the read and long settled when the read began.
#[cfg(unix)]
pub fn remember(read: &Read<'_>, sha256: &str) {
    let (before, after) = (stamp(read.before), stamp(read.after));
    if before != after || !settled(&after, read.at) {
        return;
    }
    if let Ok(mut memory) = memory().lock() {
        memory.insert(
            (after.device, after.inode),
            Remembered {
                stamp: after,
                sha256: sha256.to_string(),
            },
        );
    }
}

#[cfg(not(unix))]
pub const fn remember(_read: &Read<'_>, _sha256: &str) {}

#[cfg(unix)]
fn settled(stamp: &Stamp, read_at: SystemTime) -> bool {
    let at = |(seconds, nanoseconds): (i64, i64)| {
        let seconds = u64::try_from(seconds).ok()?;
        let nanoseconds = u32::try_from(nanoseconds).ok()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, nanoseconds))
    };
    [stamp.modified, stamp.changed].into_iter().all(|time| {
        at(time)
            .and_then(|time| time.checked_add(SETTLE))
            .is_some_and(|settled| settled <= read_at)
    })
}

/// Whether the file `metadata` describes is, as far as its timestamps show,
/// the file whose bytes hash to `sha256` when they were last read.
///
/// A caller that has just copied that file can take this as proof that the
/// copy holds those bytes, in place of reading the copy back.
#[must_use]
pub fn is_unchanged_since_hashed(metadata: &Metadata, sha256: &str) -> bool {
    recall(metadata).is_some_and(|remembered| remembered == sha256)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use tempfile::TempDir;

    fn set_times(path: &std::path::Path, seconds: i64) -> std::io::Result<()> {
        let seconds = u64::try_from(seconds).map_err(std::io::Error::other)?;
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_modified(time)
    }

    #[test]
    fn an_unchanged_settled_file_is_recalled() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, "content").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        // The change time cannot be set; read well after it.
        let read_at = SystemTime::now() + Duration::from_secs(60);

        remember(
            &Read {
                before: &metadata,
                after: &metadata,
                at: read_at,
            },
            "abc",
        );

        assert_eq!(
            recall(&fs::metadata(&path).unwrap()).as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn a_file_touched_just_before_it_was_read_is_not_remembered() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, "content").unwrap();
        let metadata = fs::metadata(&path).unwrap();

        remember(
            &Read {
                before: &metadata,
                after: &metadata,
                at: SystemTime::now(),
            },
            "racy",
        );

        assert_eq!(recall(&metadata), None);
    }

    #[test]
    fn a_file_that_changed_while_it_was_read_is_not_remembered() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, "content").unwrap();
        let before = fs::metadata(&path).unwrap();
        fs::write(&path, "longer content").unwrap();
        let after = fs::metadata(&path).unwrap();

        remember(
            &Read {
                before: &before,
                after: &after,
                at: SystemTime::now() + Duration::from_secs(60),
            },
            "torn",
        );

        assert_eq!(recall(&after), None);
    }

    #[test]
    fn a_rewritten_file_is_not_recalled() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, "content").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        remember(
            &Read {
                before: &metadata,
                after: &metadata,
                at: SystemTime::now() + Duration::from_secs(60),
            },
            "old",
        );

        // Same size, restored modification time: the change time still moves.
        fs::write(&path, "CONTENT").unwrap();
        set_times(&path, metadata.mtime()).unwrap();

        assert_eq!(recall(&fs::metadata(&path).unwrap()), None);
    }
}
