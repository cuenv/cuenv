//! Which pairs of file systems have refused to share blocks.
//!
//! Trying to clone a file costs a create, an ioctl and, when the file system
//! says no, an unlink, before the copy that follows. On a file system that
//! cannot clone (ext4, tmpfs) that is paid for every file of a restored tree.
//! The answer does not change between files, so it is asked once for each
//! pair of devices and remembered.

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// The (source, destination) device pairs that refused to clone a file.
///
/// Cloning for a pair that has not refused costs nothing here: while no pair
/// has refused, [`CloneRefusals::refused`] answers without a system call.
#[derive(Debug, Clone, Default)]
pub struct CloneRefusals {
    pairs: Arc<Mutex<HashSet<(u64, u64)>>>,
}

impl CloneRefusals {
    /// Whether a clone of `from` into the directory of `into` is known to be
    /// refused.
    #[must_use]
    pub fn refused(&self, from: &Path, into: &Path) -> bool {
        if self.pairs().is_empty() {
            return false;
        }
        devices(from, into).is_some_and(|pair| self.pairs().contains(&pair))
    }

    /// Remember a failed clone of `from` into the directory of `into` when
    /// the file system, not the file, was the reason: it cannot share blocks
    /// at all, or not across those two devices.
    pub fn note(&self, from: &Path, into: &Path, error: &io::Error) {
        if !is_refusal(error) {
            return;
        }
        if let Some(pair) = devices(from, into) {
            self.pairs().insert(pair);
        }
    }

    fn pairs(&self) -> std::sync::MutexGuard<'_, HashSet<(u64, u64)>> {
        self.pairs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `EOPNOTSUPP`, `ENOTSUP`, `EXDEV` or, from the Linux ioctl, `ENOTTY`.
fn is_refusal(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::CrossesDevices
    ) || is_inapplicable_ioctl(error)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_inapplicable_ioctl(error: &io::Error) -> bool {
    error.raw_os_error() == Some(rustix::io::Errno::NOTTY.raw_os_error())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn is_inapplicable_ioctl(_error: &io::Error) -> bool {
    false
}

#[cfg(unix)]
fn devices(from: &Path, into: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let source = std::fs::metadata(from).ok()?.dev();
    let destination = std::fs::metadata(into.parent()?).ok()?.dev();
    Some((source, destination))
}

#[cfg(not(unix))]
fn devices(_from: &Path, _into: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal() -> io::Error {
        io::Error::from(io::ErrorKind::Unsupported)
    }

    #[test]
    fn a_pair_that_refused_is_not_asked_again() {
        let directory = tempfile::TempDir::new().unwrap();
        let from = directory.path().join("blob");
        std::fs::write(&from, b"x").unwrap();
        let into = directory.path().join("out");
        let refusals = CloneRefusals::default();
        assert!(!refusals.refused(&from, &into));

        refusals.note(&from, &into, &refusal());

        assert!(refusals.refused(&from, &into));
        // A clone of the same store for another handle sees it too.
        assert!(refusals.clone().refused(&from, &into));
    }

    #[test]
    fn a_failure_that_is_not_the_file_systems_is_not_remembered() {
        let directory = tempfile::TempDir::new().unwrap();
        let from = directory.path().join("blob");
        std::fs::write(&from, b"x").unwrap();
        let into = directory.path().join("out");
        let refusals = CloneRefusals::default();

        refusals.note(&from, &into, &io::Error::from(io::ErrorKind::NotFound));
        refusals.note(
            &from,
            &into,
            &io::Error::from(io::ErrorKind::PermissionDenied),
        );

        assert!(!refusals.refused(&from, &into));
    }
}
