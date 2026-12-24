//! Inspection, integrity verification, and safe garbage collection for a local
//! CAS + ActionCache directory.
//!
//! Read-only diagnostics (`stats`, `verify`) never mutate on-disk state.
//! Destructive operations (`gc`, `prune`, `verify_and_repair`) hold an
//! exclusive cache lock throughout inspection and deletion. Tasks hold a
//! shared lock across multi-step cache use. GC also retains transitive
//! references (nested `Tree` leaves) and honors the configured grace window.

use crate::cas::LocalCas;
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::integrity::{action_record_blobs, missing_blobs, referenced_blobs};
use crate::message::ActionResult;
use bazel_remote_apis::build::bazel::remote::execution::v2::ActionResult as PbActionResult;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const CACHE_LOCK_FILE: &str = ".maintenance.lock";

/// A lock covering a local cache operation or transaction.
///
/// Callers that read an action and its blobs, or write blobs and then commit
/// their action, must hold this guard for the whole transaction.
#[derive(Debug)]
#[must_use]
pub struct CacheUseGuard {
    file: File,
}

impl CacheUseGuard {
    /// Take a shared cache lock without waiting for concurrent maintenance.
    ///
    /// # Errors
    /// Returns an error if maintenance is active or the lock file cannot be
    /// opened. The cache root must already exist.
    pub fn acquire(root: &Path) -> Result<Self> {
        if let Some(lock) = try_lock_shared_if_present(root)? {
            return Ok(lock);
        }
        let path = root.join(CACHE_LOCK_FILE);
        let file = open_lock_file(&path)?;
        lock_result(file.try_lock_shared(), &path, "maintenance is running")?;
        Ok(Self { file })
    }
}

impl Drop for CacheUseGuard {
    fn drop(&mut self) {
        // A concurrent fork can inherit this open file description until exec.
        // Unlock explicitly so the child's descriptor cannot prolong the lock.
        if let Err(error) = self.file.unlock() {
            tracing::warn!(%error, "failed to release cache lock");
        }
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    // The same file must coordinate all users, even after the last lock ends.
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| Error::io(error, path, "open cache lock"))
}

fn lock_result(
    result: std::result::Result<(), TryLockError>,
    path: &Path,
    busy: &str,
) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(Error::Busy {
            reason: busy.to_owned(),
        }),
        Err(TryLockError::Error(error)) => Err(Error::io(error, path, "lock cache")),
    }
}

fn try_lock_cache_exclusively(root: &Path) -> Result<Option<CacheUseGuard>> {
    match fs::metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(error, root, "stat cache root")),
    }

    let path = root.join(CACHE_LOCK_FILE);
    let file = open_lock_file(&path)?;
    // An exclusive request must not wait: a task may acquire another shared
    // lock while holding a shared lock for its transaction.
    lock_result(file.try_lock(), &path, "another process is using the cache")?;
    Ok(Some(CacheUseGuard { file }))
}

fn try_lock_shared_if_present(root: &Path) -> Result<Option<CacheUseGuard>> {
    let path = root.join(CACHE_LOCK_FILE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(error, &path, "open cache lock")),
    };
    lock_result(file.try_lock_shared(), &path, "maintenance is running")?;
    Ok(Some(CacheUseGuard { file }))
}

/// Summary statistics for a local cuenv cache root.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheStats {
    /// On-disk root directory inspected.
    pub root: PathBuf,
    /// Number of blob files under `cas/sha256`.
    pub cas_blobs: u64,
    /// Total bytes occupied by blob files under `cas/sha256`.
    pub cas_bytes: u64,
    /// Number of action-cache entries under `ac/sha256`.
    pub action_entries: u64,
    /// Total bytes occupied by action-cache entries under `ac/sha256`.
    pub action_bytes: u64,
    /// Total bytes currently sitting in `tmp/` staging directories.
    pub temp_bytes: u64,
    /// Total bytes currently sitting in `exec/` sandbox roots.
    pub exec_bytes: u64,
    /// Total bytes in everything else under the root (hermetic task homes,
    /// downloaded tools, and the like). Cleanup does not manage these, so a
    /// size limit does not count them, but they take the same disk.
    #[serde(default)]
    pub other_bytes: u64,
}

impl CacheStats {
    /// Total bytes across CAS, ActionCache, `tmp/`, `exec/`, and everything
    /// else under the root.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.cas_bytes
            .saturating_add(self.action_bytes)
            .saturating_add(self.temp_bytes)
            .saturating_add(self.exec_bytes)
            .saturating_add(self.other_bytes)
    }
}

/// A corrupt CAS blob discovered during verification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CorruptBlob {
    /// Expected SHA-256 hex digest derived from the blob's on-disk path.
    pub expected_hash: String,
    /// Actual SHA-256 hex digest computed from the file's bytes, if readable.
    pub actual_hash: Option<String>,
    /// On-disk path of the blob.
    pub path: PathBuf,
    /// Human-readable reason for the failure.
    pub reason: String,
}

/// A corrupt or dangling ActionCache entry discovered during verification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InvalidActionEntry {
    /// SHA-256 hex digest derived from the entry's on-disk path.
    pub action_hash: String,
    /// On-disk path of the entry.
    pub path: PathBuf,
    /// Human-readable reason (decode error or missing referenced blobs).
    pub reason: String,
    /// Referenced CAS digests missing from the local store, if decoded.
    pub missing_blobs: Vec<String>,
}

/// Result of a read-only integrity check over a local cache root.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyReport {
    /// On-disk root directory verified.
    pub root: PathBuf,
    /// Total CAS blobs checked.
    pub cas_blobs_checked: u64,
    /// Total ActionCache entries checked.
    pub action_entries_checked: u64,
    /// Corrupt or unreadable CAS blobs.
    pub corrupt_blobs: Vec<CorruptBlob>,
    /// Undecodable or dangling ActionCache entries.
    pub invalid_actions: Vec<InvalidActionEntry>,
}

impl VerifyReport {
    /// True when no corrupt blobs or invalid/dangling action entries were found.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.corrupt_blobs.is_empty() && self.invalid_actions.is_empty()
    }
}

/// Collect disk-usage and entry-count statistics for a local cache root.
///
/// Missing subdirectories (`cas/sha256`, `ac/sha256`, `tmp`, `exec`) are
/// treated as empty rather than errors so `cuenv cache stats` works on a fresh
/// machine before any task has run.
///
/// # Errors
///
/// Returns an I/O error if an existing cache directory cannot be traversed.
pub fn stats(root: &Path) -> Result<CacheStats> {
    let (cas_blobs, cas_bytes) = walk_files(&root.join("cas").join("sha256"))?;
    let (action_entries, action_bytes) = walk_files(&root.join("ac").join("sha256"))?;
    let (_, temp_bytes) = walk_files(&root.join("tmp"))?;
    let (_, exec_bytes) = walk_files(&root.join("exec"))?;
    let other_bytes = other_bytes(root)?;

    Ok(CacheStats {
        root: root.to_path_buf(),
        cas_blobs,
        cas_bytes,
        action_entries,
        action_bytes,
        temp_bytes,
        exec_bytes,
        other_bytes,
    })
}

/// Bytes under `root` outside the directories [`stats`] counts one by one.
fn other_bytes(root: &Path) -> Result<u64> {
    let entries = match fs::read_dir(root) {
        Ok(read) => read,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Error::io(e, root, "read_dir")),
    };
    let mut bytes = 0_u64;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(e, root, "read_dir entry"))?;
        let path = entry.path();
        if ["cas", "ac", "tmp", "exec"]
            .iter()
            .any(|counted| entry.file_name() == *counted)
        {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(e, &path, "metadata")),
        };
        bytes = bytes.saturating_add(if meta.is_dir() {
            walk_files(&path)?.1
        } else {
            meta.len()
        });
    }
    Ok(bytes)
}

/// Perform a read-only integrity check of all local CAS blobs and ActionCache
/// entries under `root`.
///
/// Every CAS blob is re-hashed and compared against its path-derived SHA-256
/// digest. Every ActionCache entry is decoded as a REAPI `ActionResult` and
/// checked transitively with [`missing_blobs`] so dangling output files or
/// nested `Tree` entries are surfaced.
///
/// # Errors
///
/// Returns an error if the local store directories cannot be opened or
/// traversed.
pub async fn verify(root: &Path) -> Result<VerifyReport> {
    let _lock = try_lock_shared_if_present(root)?;
    verify_unlocked(root).await
}

async fn verify_unlocked(root: &Path) -> Result<VerifyReport> {
    let mut report = VerifyReport {
        root: root.to_path_buf(),
        ..VerifyReport::default()
    };

    let cas_root = root.join("cas").join("sha256");
    if cas_root.exists() {
        for (expected_hash, path) in collect_sharded_entries(&cas_root)? {
            report.cas_blobs_checked += 1;
            match hash_file(&path) {
                Ok(actual_hash) => {
                    if actual_hash != expected_hash {
                        report.corrupt_blobs.push(CorruptBlob {
                            expected_hash,
                            actual_hash: Some(actual_hash),
                            path,
                            reason: "SHA-256 content digest does not match path".to_string(),
                        });
                    }
                }
                Err(error) => {
                    report.corrupt_blobs.push(CorruptBlob {
                        expected_hash,
                        actual_hash: None,
                        path,
                        reason: error.to_string(),
                    });
                }
            }
        }
    }

    let ac_root = root.join("ac").join("sha256");
    if ac_root.exists() {
        let local_cas = LocalCas::for_inspection(root);

        for (action_hash, path) in collect_sharded_entries(&ac_root)? {
            report.action_entries_checked += 1;
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    report.invalid_actions.push(InvalidActionEntry {
                        action_hash,
                        path,
                        reason: format!("unreadable action entry: {error}"),
                        missing_blobs: Vec::new(),
                    });
                    continue;
                }
            };

            let proto = match PbActionResult::decode(bytes.as_slice()) {
                Ok(proto) => proto,
                Err(error) => {
                    report.invalid_actions.push(InvalidActionEntry {
                        action_hash,
                        path,
                        reason: format!("invalid ActionResult protobuf: {error}"),
                        missing_blobs: Vec::new(),
                    });
                    continue;
                }
            };

            let result = match ActionResult::from_proto(&proto) {
                Ok(result) => result,
                Err(error) => {
                    report.invalid_actions.push(InvalidActionEntry {
                        action_hash,
                        path,
                        reason: format!("invalid ActionResult fields: {error}"),
                        missing_blobs: Vec::new(),
                    });
                    continue;
                }
            };

            match missing_blobs(&local_cas, &result).await {
                Ok(missing) if missing.is_empty() => {}
                Ok(missing) => {
                    report.invalid_actions.push(InvalidActionEntry {
                        action_hash,
                        path,
                        reason: format!("references {} missing CAS blob(s)", missing.len()),
                        missing_blobs: missing.iter().map(Digest::to_resource).collect(),
                    });
                }
                Err(error) => {
                    report.invalid_actions.push(InvalidActionEntry {
                        action_hash,
                        path,
                        reason: format!("referential integrity check failed: {error}"),
                        missing_blobs: Vec::new(),
                    });
                }
            }
        }
    }

    Ok(report)
}

/// Default age below which GC retains otherwise-evictable cache entries.
pub const DEFAULT_GC_GRACE_WINDOW: Duration = Duration::from_mins(10);

/// Options controlling [`gc`].
#[derive(Debug, Clone)]
pub struct GcOptions {
    /// Target upper bound on total local cache size (CAS + ActionCache bytes).
    pub max_bytes: Option<u64>,
    /// Evict `ActionCache` entries older than this duration.
    pub max_age: Option<Duration>,
    /// Protect blobs, action entries, and staging directories modified more
    /// recently than this window, even when the cache is idle.
    pub grace_window: Duration,
    /// Compute the exact eviction set without deleting any files.
    pub dry_run: bool,
    /// Longest the whole pass may take, from the moment it holds the cache
    /// lock. `None` runs to completion.
    ///
    /// The scan has all of it; if the scan alone uses it up, nothing is
    /// deleted ([`GcStop::Scanning`]). Otherwise action entries may use the
    /// first half of what is left, and unreferenced blobs and stale staging
    /// directories the rest ([`GcStop::Deleting`]). A pass that stops leaves
    /// what it did not reach for the next one. That is safe because blobs are
    /// only deleted after the action entries that named them, so a stop
    /// between any two deletions leaves no entry naming a missing blob.
    pub time_limit: Option<Duration>,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            max_bytes: None,
            max_age: None,
            grace_window: DEFAULT_GC_GRACE_WINDOW,
            dry_run: false,
            time_limit: None,
        }
    }
}

/// Options controlling [`prune`].
#[derive(Debug, Clone)]
pub struct PruneOptions {
    /// Protect blobs and temp staging directories modified more recently than
    /// this window.
    pub grace_window: Duration,
    /// Compute the unreferenced set without deleting any files.
    pub dry_run: bool,
}

impl Default for PruneOptions {
    fn default() -> Self {
        Self {
            grace_window: DEFAULT_GC_GRACE_WINDOW,
            dry_run: false,
        }
    }
}

/// Summary of a [`gc`] or [`prune`] pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GcReport {
    /// On-disk root directory cleaned.
    pub root: PathBuf,
    /// True when no files were actually deleted.
    pub dry_run: bool,
    /// Number of `ActionCache` entries removed (or selected in dry-run mode).
    pub actions_removed: u64,
    /// Bytes freed from `ac/sha256`.
    pub actions_bytes_freed: u64,
    /// Number of unreferenced CAS blobs removed (or selected in dry-run mode).
    pub blobs_removed: u64,
    /// Bytes freed from `cas/sha256`.
    pub blobs_bytes_freed: u64,
    /// Number of stale `tmp/` entries removed (or selected in dry-run mode).
    pub temp_entries_removed: u64,
    /// Bytes freed from `tmp/`.
    pub temp_bytes_freed: u64,
    /// Unreferenced CAS blobs skipped because they were within `grace_window`.
    pub protected_recent_blobs: u64,
    /// Eligible `ActionCache` entries skipped because they were within `grace_window`.
    pub protected_recent_actions: u64,
    /// Why the pass stopped before finishing, when it stopped at
    /// [`GcOptions::time_limit`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<GcStop>,
}

/// Where a pass was when it reached [`GcOptions::time_limit`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GcStop {
    /// Still reading the cache; nothing was deleted. The cache is too large
    /// to scan within the limit.
    Scanning,
    /// Deleting; some of what the options selected is still there.
    Deleting,
}

/// When a [`gc`] pass must stop.
enum Deadline {
    Unbounded,
    At(Instant),
    /// Tests only: stops after this many checks, so a test decides exactly
    /// between which two deletions a pass ends.
    #[cfg(test)]
    Checks(std::sync::atomic::AtomicUsize),
}

impl Deadline {
    fn after(start: Instant, limit: Option<Duration>) -> Self {
        limit.map_or(Self::Unbounded, |limit| Self::At(start + limit))
    }

    fn passed(&self) -> bool {
        match self {
            Self::Unbounded => false,
            Self::At(at) => Instant::now() >= *at,
            #[cfg(test)]
            Self::Checks(left) => {
                use std::sync::atomic::Ordering;
                left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_err()
            }
        }
    }

    /// Halfway between now and this deadline.
    fn halfway(&self) -> Self {
        match self {
            Self::Unbounded => Self::Unbounded,
            Self::At(at) => {
                let now = Instant::now();
                Self::At(now + at.saturating_duration_since(now) / 2)
            }
            #[cfg(test)]
            Self::Checks(left) => Self::Checks(std::sync::atomic::AtomicUsize::new(
                left.load(std::sync::atomic::Ordering::SeqCst) / 2,
            )),
        }
    }
}

impl GcReport {
    /// Total bytes freed across ActionCache, CAS, and `tmp/`.
    #[must_use]
    pub fn total_bytes_freed(&self) -> u64 {
        self.actions_bytes_freed
            .saturating_add(self.blobs_bytes_freed)
            .saturating_add(self.temp_bytes_freed)
    }
}

/// Summary of [`verify_and_repair`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepairReport {
    /// Findings from the initial verification pass.
    pub verify: VerifyReport,
    /// Number of corrupt CAS blobs deleted.
    pub blobs_removed: u64,
    /// Number of invalid or dangling `ActionCache` entries deleted.
    pub actions_removed: u64,
}

struct IndexedEntry {
    hash: String,
    path: PathBuf,
    size: u64,
    mtime: SystemTime,
}

/// Garbage-collect a local cache root, evicting aged or excess `ActionCache`
/// entries and sweeping unreferenced CAS blobs and stale `tmp/` directories.
///
/// Transitive references (including nested `Tree` file leaves) of every
/// surviving `ActionCache` entry are retained, and any entry modified within
/// `options.grace_window` is protected from deletion.
///
/// # Errors
///
/// Returns an error if the cache is busy, its directories cannot be read, or
/// files cannot be removed.
pub async fn gc(root: &Path, options: GcOptions) -> Result<GcReport> {
    // A dry run deletes nothing, so it has no time limit to keep.
    let limit = options.time_limit.filter(|_| !options.dry_run);
    gc_until(root, options, Deadline::after(Instant::now(), limit)).await
}

async fn gc_until(root: &Path, options: GcOptions, deadline: Deadline) -> Result<GcReport> {
    let now = SystemTime::now();
    let mut report = GcReport {
        root: root.to_path_buf(),
        dry_run: options.dry_run,
        ..GcReport::default()
    };

    let _lock = if options.dry_run {
        try_lock_shared_if_present(root)?
    } else {
        let Some(lock) = try_lock_cache_exclusively(root)? else {
            return Ok(report);
        };
        Some(lock)
    };
    let cas_root = root.join("cas").join("sha256");
    let ac_root = root.join("ac").join("sha256");
    let local_cas = LocalCas::for_inspection(root);

    // Index all CAS blobs with size and mtime.
    let mut cas_blobs: HashMap<String, IndexedEntry> = HashMap::new();
    if cas_root.exists() {
        for (hash, path) in collect_sharded_entries(&cas_root)? {
            if deadline.passed() {
                return Ok(stopped_scanning(report));
            }
            if let Ok(meta) = fs::metadata(&path) {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                cas_blobs.insert(
                    hash.clone(),
                    IndexedEntry {
                        hash,
                        path,
                        size: meta.len(),
                        mtime,
                    },
                );
            }
        }
    }

    // Index all ActionCache entries sorted oldest-first.
    let mut ac_entries: Vec<IndexedEntry> = Vec::new();
    if ac_root.exists() {
        for (hash, path) in collect_sharded_entries(&ac_root)? {
            if deadline.passed() {
                return Ok(stopped_scanning(report));
            }
            if let Ok(meta) = fs::metadata(&path) {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                ac_entries.push(IndexedEntry {
                    hash,
                    path,
                    size: meta.len(),
                    mtime,
                });
            }
        }
    }
    ac_entries.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.hash.cmp(&b.hash)));

    // Resolve transitive CAS blob hashes referenced by each ActionCache entry.
    let mut ac_refs: Vec<HashSet<String>> = Vec::with_capacity(ac_entries.len());
    for entry in &ac_entries {
        if deadline.passed() {
            return Ok(stopped_scanning(report));
        }
        let mut refs = HashSet::new();
        if let Ok(bytes) = fs::read(&entry.path)
            && let Ok(proto) = PbActionResult::decode(bytes.as_slice())
            && let Ok(result) = ActionResult::from_proto(&proto)
            && let Ok(digests) = referenced_blobs(&local_cas, &result).await
        {
            for digest in digests {
                refs.insert(digest.hash);
            }
        }
        // What explains the entry lives as long as the entry does.
        if let Some(blob) = cas_blobs.get(&entry.hash)
            && let Ok(action) = Digest::try_new(entry.hash.clone(), blob.size)
        {
            for digest in action_record_blobs(&local_cas, &action).await {
                refs.insert(digest.hash);
            }
        }
        ac_refs.push(refs);
    }

    // Determine which ActionCache entries to evict by age, then by size budget.
    let mut evicted_ac = vec![false; ac_entries.len()];
    if let Some(max_age) = options.max_age {
        for (idx, entry) in ac_entries.iter().enumerate() {
            let age = now.duration_since(entry.mtime).unwrap_or_default();
            if age > max_age {
                if is_within_grace(entry.mtime, now, options.grace_window) {
                    report.protected_recent_actions += 1;
                } else {
                    evicted_ac[idx] = true;
                }
            }
        }
    }

    // Build reference counts from surviving ActionCache entries.
    let mut ref_counts: HashMap<String, usize> = HashMap::new();
    for (idx, refs) in ac_refs.iter().enumerate() {
        if evicted_ac[idx] {
            continue;
        }
        for hash in refs {
            *ref_counts.entry(hash.clone()).or_insert(0) += 1;
        }
    }

    // Enforce max_bytes budget by evicting oldest surviving ActionCache entries.
    if let Some(max_bytes) = options.max_bytes {
        let mut live_bytes: u64 = ac_entries
            .iter()
            .enumerate()
            .filter(|(idx, _)| !evicted_ac[*idx])
            .map(|(_, entry)| entry.size)
            .sum();
        for (hash, blob) in &cas_blobs {
            let referenced = ref_counts.get(hash).copied().unwrap_or(0) > 0;
            if referenced || is_within_grace(blob.mtime, now, options.grace_window) {
                live_bytes = live_bytes.saturating_add(blob.size);
            }
        }

        for (idx, entry) in ac_entries.iter().enumerate() {
            if live_bytes <= max_bytes {
                break;
            }
            if evicted_ac[idx] {
                continue;
            }
            if is_within_grace(entry.mtime, now, options.grace_window) {
                report.protected_recent_actions += 1;
                continue;
            }
            evicted_ac[idx] = true;
            live_bytes = live_bytes.saturating_sub(entry.size);
            for hash in &ac_refs[idx] {
                if let Some(count) = ref_counts.get_mut(hash) {
                    *count = count.saturating_sub(1);
                    if *count == 0
                        && let Some(blob) = cas_blobs.get(hash)
                        && !is_within_grace(blob.mtime, now, options.grace_window)
                    {
                        live_bytes = live_bytes.saturating_sub(blob.size);
                    }
                }
            }
        }
    }

    // Delete evicted ActionCache entries. Past the time for them, an entry
    // stays, and so does what it names: its references count again.
    let entries_deadline = deadline.halfway();
    for (idx, entry) in ac_entries.iter().enumerate() {
        if !evicted_ac[idx] {
            continue;
        }
        if entries_deadline.passed() {
            evicted_ac[idx] = false;
            for hash in &ac_refs[idx] {
                *ref_counts.entry(hash.clone()).or_insert(0) += 1;
            }
            report.stopped = Some(GcStop::Deleting);
            continue;
        }
        if !options.dry_run {
            remove_file_if_exists(&entry.path)?;
        }
        report.actions_removed += 1;
        report.actions_bytes_freed = report.actions_bytes_freed.saturating_add(entry.size);
    }

    // Sweep unreferenced CAS blobs older than the grace window.
    let mut cas_list: Vec<&IndexedEntry> = cas_blobs.values().collect();
    cas_list.sort_by(|a, b| a.hash.cmp(&b.hash));
    for blob in cas_list {
        let referenced = ref_counts.get(&blob.hash).copied().unwrap_or(0) > 0;
        if referenced {
            continue;
        }
        if deadline.passed() {
            report.stopped = Some(GcStop::Deleting);
            break;
        }
        if is_within_grace(blob.mtime, now, options.grace_window) {
            report.protected_recent_blobs += 1;
            continue;
        }
        if !options.dry_run {
            remove_file_if_exists(&blob.path)?;
        }
        report.blobs_removed += 1;
        report.blobs_bytes_freed = report.blobs_bytes_freed.saturating_add(blob.size);
    }

    // Sweep stale tmp/ entries older than the grace window.
    let tmp_root = root.join("tmp");
    if tmp_root.exists() {
        let entries = match fs::read_dir(&tmp_root) {
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(report),
            Err(e) => return Err(Error::io(e, &tmp_root, "read_dir")),
        };
        for entry in entries {
            let entry = entry.map_err(|e| Error::io(e, &tmp_root, "read_dir entry"))?;
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(e, &path, "metadata")),
            };
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if is_within_grace(mtime, now, options.grace_window) {
                continue;
            }
            if deadline.passed() {
                report.stopped = Some(GcStop::Deleting);
                break;
            }
            let bytes = if meta.is_dir() {
                walk_files(&path)?.1
            } else {
                meta.len()
            };
            if !options.dry_run {
                if meta.is_dir() {
                    if let Err(e) = fs::remove_dir_all(&path)
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        return Err(Error::io(e, &path, "remove_dir_all"));
                    }
                } else {
                    remove_file_if_exists(&path)?;
                }
            }
            report.temp_entries_removed += 1;
            report.temp_bytes_freed = report.temp_bytes_freed.saturating_add(bytes);
        }
    }

    Ok(report)
}

fn stopped_scanning(mut report: GcReport) -> GcReport {
    report.stopped = Some(GcStop::Scanning);
    report
}

/// Remove unreferenced CAS blobs and stale `tmp/` staging entries without
/// evicting any valid `ActionCache` entries.
///
/// # Errors
///
/// Returns an error if the cache directories cannot be read or files cannot be
/// removed.
pub async fn prune(root: &Path, options: PruneOptions) -> Result<GcReport> {
    gc(
        root,
        GcOptions {
            max_bytes: None,
            max_age: None,
            grace_window: options.grace_window,
            dry_run: options.dry_run,
            time_limit: None,
        },
    )
    .await
}

/// Verify a local cache root and remove any corrupt CAS blobs and invalid or
/// dangling `ActionCache` entries.
///
/// Runs a second check after deleting corrupt blobs so any `ActionCache`
/// entries that became dangling due to a deleted corrupt blob are also removed.
///
/// # Errors
///
/// Returns an error if the cache is busy, it cannot be read, or corrupt
/// entries cannot be deleted.
pub async fn verify_and_repair(root: &Path) -> Result<RepairReport> {
    let Some(_lock) = try_lock_cache_exclusively(root)? else {
        return Ok(RepairReport {
            verify: VerifyReport {
                root: root.to_path_buf(),
                ..VerifyReport::default()
            },
            ..RepairReport::default()
        });
    };

    let initial = verify_unlocked(root).await?;
    let mut blobs_removed = 0u64;
    let mut actions_removed = 0u64;

    for blob in &initial.corrupt_blobs {
        if remove_file_if_exists(&blob.path)? {
            blobs_removed += 1;
        }
    }
    for action in &initial.invalid_actions {
        if remove_file_if_exists(&action.path)? {
            actions_removed += 1;
        }
    }

    // If any corrupt blobs were removed, re-verify so newly dangling AC entries
    // are also cleaned up.
    if blobs_removed > 0 {
        let follow_up = verify_unlocked(root).await?;
        for action in &follow_up.invalid_actions {
            if remove_file_if_exists(&action.path)? {
                actions_removed += 1;
            }
        }
    }

    Ok(RepairReport {
        verify: initial,
        blobs_removed,
        actions_removed,
    })
}

fn is_within_grace(mtime: SystemTime, now: SystemTime, grace: Duration) -> bool {
    if grace.is_zero() {
        return false;
    }
    match now.duration_since(mtime) {
        Ok(age) => age < grace,
        // Future mtime (clock skew) is treated as recent.
        Err(_) => true,
    }
}

fn remove_file_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io(e, path, "remove_file")),
    }
}

fn walk_files(dir: &Path) -> Result<(u64, u64)> {
    if !dir.exists() {
        return Ok((0, 0));
    }

    let mut count: u64 = 0;
    let mut bytes: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(e, &current, "read_dir")),
        };

        for entry in entries {
            let entry = entry.map_err(|e| Error::io(e, &current, "read_dir entry"))?;
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(e, &path, "metadata")),
            };

            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                count = count.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }

    Ok((count, bytes))
}

fn collect_sharded_entries(base: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut entries = Vec::new();
    let prefixes = match fs::read_dir(base) {
        Ok(read) => read,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(entries),
        Err(e) => return Err(Error::io(e, base, "read_dir")),
    };

    for prefix_entry in prefixes {
        let prefix_entry = prefix_entry.map_err(|e| Error::io(e, base, "read_dir entry"))?;
        let prefix_path = prefix_entry.path();
        let meta = prefix_entry
            .metadata()
            .map_err(|e| Error::io(e, &prefix_path, "metadata"))?;
        if !meta.is_dir() {
            continue;
        }
        let Some(prefix_name) = prefix_entry.file_name().to_str().map(str::to_string) else {
            continue;
        };

        for file_entry in
            fs::read_dir(&prefix_path).map_err(|e| Error::io(e, &prefix_path, "read_dir"))?
        {
            let file_entry =
                file_entry.map_err(|e| Error::io(e, &prefix_path, "read_dir entry"))?;
            let file_path = file_entry.path();
            let file_meta = file_entry
                .metadata()
                .map_err(|e| Error::io(e, &file_path, "metadata"))?;
            if !file_meta.is_file() {
                continue;
            }
            let Some(rest_name) = file_entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            entries.push((format!("{prefix_name}{rest_name}"), file_path));
        }
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|e| Error::io(e, path, "open"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| Error::io(e, path, "read"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action_cache::{ActionCache, LocalActionCache};
    use crate::cas::Cas;
    use crate::links::LinkPolicy;
    use crate::merkle::TreeStore;
    use crate::message::{OutputDirectory, OutputFile};

    #[test]
    fn stats_counts_what_cleanup_does_not_manage() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("task-home").join("nested")).unwrap();
        fs::write(
            dir.path().join("task-home").join("nested").join("f"),
            [0_u8; 100],
        )
        .unwrap();
        fs::write(dir.path().join("loose-file"), [0_u8; 20]).unwrap();

        let stats = stats(dir.path()).unwrap();

        assert_eq!(stats.other_bytes, 120);
        assert_eq!(stats.total_bytes(), 120);
        assert_eq!((stats.cas_bytes, stats.exec_bytes), (0, 0));
    }

    #[tokio::test]
    async fn stats_and_verify_succeed_on_healthy_local_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let blob = cas.put_bytes(b"hello world").await.unwrap();
        let action_digest = Digest::of_bytes(b"action-1");
        let result = ActionResult {
            exit_code: 0,
            output_files: vec![OutputFile {
                path: "out.txt".into(),
                digest: blob.clone(),
                is_executable: false,
            }],
            ..Default::default()
        };
        ac.update(&action_digest, &result).await.unwrap();

        let s = stats(dir.path()).unwrap();
        assert_eq!(s.cas_blobs, 1);
        assert_eq!(s.cas_bytes, 11);
        assert_eq!(s.action_entries, 1);
        assert!(s.action_bytes > 0);

        let report = verify(dir.path()).await.unwrap();
        assert!(report.is_ok(), "expected healthy cache, got {report:?}");
        assert_eq!(report.cas_blobs_checked, 1);
        assert_eq!(report.action_entries_checked, 1);
    }

    #[tokio::test]
    async fn verify_detects_corrupt_blob_and_dangling_action_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let blob = cas.put_bytes(b"original").await.unwrap();
        let missing = Digest::of_bytes(b"never-stored");
        let action_digest = Digest::of_bytes(b"action-dangling");
        ac.update(
            &action_digest,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "missing.txt".into(),
                    digest: missing,
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Corrupt the stored CAS blob on disk.
        let blob_path = cas.blob_path(&blob).unwrap();
        crate::cas::tests_support::overwrite(&blob_path, b"tampered");

        let report = verify(dir.path()).await.unwrap();
        assert!(!report.is_ok());
        assert_eq!(report.corrupt_blobs.len(), 1);
        assert_eq!(report.corrupt_blobs[0].expected_hash, blob.hash);
        assert_eq!(report.invalid_actions.len(), 1);
        assert_eq!(report.invalid_actions[0].action_hash, action_digest.hash);
        assert_eq!(report.invalid_actions[0].missing_blobs.len(), 1);
    }

    #[test]
    fn stats_handles_missing_cache_root_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let nonexistent = dir.path().join("does-not-exist");
        let s = stats(&nonexistent).unwrap();
        assert_eq!(s.cas_blobs, 0);
        assert_eq!(s.action_entries, 0);
        assert_eq!(s.total_bytes(), 0);
    }

    #[tokio::test]
    async fn transaction_protects_reused_old_blob_from_concurrent_prune()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        const CHILD_CACHE_ROOT: &str = "CUENV_TEST_PRUNE_CONCURRENT_CACHE_ROOT";
        let options = PruneOptions {
            grace_window: Duration::ZERO,
            dry_run: false,
        };
        if let Some(root) = std::env::var_os(CHILD_CACHE_ROOT) {
            let error = prune(Path::new(&root), options).await.unwrap_err();
            assert!(error.to_string().contains("local cache is busy"));
            return Ok(());
        }

        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let cas = LocalCas::open(root)?;
        let ac = LocalActionCache::open(root)?;
        let blob = cas.put_bytes(b"reused local output").await?;
        let blob_path = cas.blob_path(&blob)?;
        File::open(&blob_path)?.set_modified(SystemTime::UNIX_EPOCH)?;
        let staged_path = root.join("tmp/in-flight");
        fs::write(&staged_path, b"staging")?;

        let transaction = CacheUseGuard::acquire(root)?;
        assert_eq!(cas.put_bytes(b"reused local output").await?, blob);
        assert_eq!(
            fs::metadata(&blob_path)?.modified()?,
            SystemTime::UNIX_EPOCH
        );

        let child = std::process::Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("maintenance::tests::transaction_protects_reused_old_blob_from_concurrent_prune")
            .env(CHILD_CACHE_ROOT, root)
            .output()?;
        assert!(
            child.status.success(),
            "concurrent prune check failed: {}",
            String::from_utf8_lossy(&child.stdout)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        let error = verify_and_repair(root).await.unwrap_err();
        assert!(error.to_string().contains("local cache is busy"));
        assert!(staged_path.exists());

        ac.update(
            &Digest::of_bytes(b"action referencing the reused local output"),
            &ActionResult {
                output_files: vec![OutputFile {
                    path: "output".to_owned(),
                    digest: blob.clone(),
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await?;
        drop(transaction);

        let report = prune(root, options).await?;
        assert_eq!(report.blobs_removed, 0);
        assert_eq!(report.temp_entries_removed, 1);
        assert_eq!(cas.get(&blob).await?, b"reused local output");
        assert!(verify(root).await?.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn exclusive_maintenance_blocks_cache_operations() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::io_no_path(e, "tempdir"))?;
        let root = dir.path();
        let cas = LocalCas::open(root)?;
        let ac = LocalActionCache::open(root)?;
        let blob = cas.put_bytes(b"existing blob").await?;

        let lock = try_lock_cache_exclusively(root)?;
        let read = cas.get(&blob).await.unwrap_err();
        let write = cas.put_bytes(b"new blob").await.unwrap_err();
        let update = ac
            .update(&blob, &ActionResult::default())
            .await
            .unwrap_err();
        for error in [read, write, update] {
            assert!(error.to_string().contains("local cache is busy"));
        }
        drop(lock);

        assert!(cas.contains(&blob).await?);
        assert!(ac.lookup(&blob).await?.is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_lock_releases_it_with_inherited_descriptors_open()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let shared = CacheUseGuard::acquire(root)?;
        // A child created by fork holds a duplicate of the parent's descriptor
        // until exec closes it. Keep a duplicate open to model that interval.
        let inherited_shared = shared.file.try_clone()?;
        drop(shared);

        let exclusive = try_lock_cache_exclusively(root)?
            .ok_or_else(|| Error::configuration("temporary cache root disappeared"))?;
        let inherited_exclusive = exclusive.file.try_clone()?;
        drop(exclusive);

        let shared = CacheUseGuard::acquire(root)?;
        drop((shared, inherited_shared, inherited_exclusive));
        Ok(())
    }

    #[tokio::test]
    async fn inspection_does_not_create_lock_or_missing_cache_directories() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::io_no_path(e, "tempdir"))?;
        let root = dir.path();
        LocalActionCache::open(root)?;
        assert!(verify(root).await?.is_ok());
        let report = gc(
            root,
            GcOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .await?;

        assert!(report.dry_run);
        assert!(!root.join(CACHE_LOCK_FILE).exists());
        assert!(!root.join("cas").exists());
        Ok(())
    }

    #[tokio::test]
    async fn prune_preserves_transitive_tree_leaves_and_grace_window_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        // Build a nested output directory tree stored in CAS.
        let out_src = tempfile::tempdir().unwrap();
        fs::create_dir_all(out_src.path().join("sub")).unwrap();
        fs::write(out_src.path().join("sub/leaf.txt"), b"nested leaf content").unwrap();
        let built = TreeStore::new(&cas, LinkPolicy::contained())
            .build_output(out_src.path())
            .await
            .unwrap();
        let tree_digest = built.tree_digest.clone();
        let action_digest = Digest::of_bytes(b"action-with-tree");
        ac.update(
            &action_digest,
            &ActionResult {
                exit_code: 0,
                output_directories: vec![OutputDirectory {
                    path: "dist".into(),
                    tree_digest: tree_digest.clone(),
                    root_directory_digest: Some(built.root_directory_digest.clone()),
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Write an unreferenced blob simulating an in-flight task whose AC entry is pending.
        let pending_blob = cas.put_bytes(b"in-flight pending output").await.unwrap();

        // With a 10-minute grace window, the pending blob must be protected.
        let protected = prune(dir.path(), PruneOptions::default()).await.unwrap();
        assert_eq!(protected.blobs_removed, 0);
        assert_eq!(protected.protected_recent_blobs, 1);
        assert!(cas.contains(&pending_blob).await.unwrap());

        // With zero grace window, the unreferenced blob is swept while the
        // Tree and its nested leaf blob remain intact.
        let swept = prune(
            dir.path(),
            PruneOptions {
                grace_window: Duration::ZERO,
                dry_run: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(swept.blobs_removed, 1);
        assert!(!cas.contains(&pending_blob).await.unwrap());
        assert!(verify(dir.path()).await.unwrap().is_ok());
    }

    /// What explains an entry (its action, command and input directories) is
    /// kept while the entry is, and swept with the same rules once it is not
    /// named by any entry.
    #[tokio::test]
    async fn a_sweep_keeps_the_records_that_explain_a_live_entry() {
        use crate::message::{
            ACTION_SEMANTICS_VERSION, Action, Command, Directory, DirectoryNode, Platform,
        };
        use crate::reapi::CanonicalMessage;

        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let mut stored = Vec::new();
        for name in ["live", "orphan"] {
            let file = cas.put_bytes(name.as_bytes()).await.unwrap();
            let leaf = Directory {
                files: vec![crate::message::FileNode {
                    name: "input.txt".to_string(),
                    digest: file,
                    is_executable: false,
                }],
                ..Directory::default()
            };
            let leaf_digest = cas
                .put_bytes(&leaf.to_canonical_bytes().unwrap())
                .await
                .unwrap();
            let root = Directory {
                directories: vec![DirectoryNode {
                    name: format!("{name}-dir"),
                    digest: leaf_digest.clone(),
                }],
                ..Directory::default()
            };
            let root_digest = cas
                .put_bytes(&root.to_canonical_bytes().unwrap())
                .await
                .unwrap();
            let command = Command {
                arguments: vec![name.to_string()],
                ..Command::default()
            };
            let command_digest = cas
                .put_bytes(&command.to_canonical_bytes().unwrap())
                .await
                .unwrap();
            let action = Action {
                command_digest: command_digest.clone(),
                input_root_digest: root_digest.clone(),
                platform: Platform::default(),
                action_semantics_version: ACTION_SEMANTICS_VERSION,
            };
            let action_digest = cas
                .put_bytes(&action.to_canonical_bytes().unwrap())
                .await
                .unwrap();
            stored.push((
                name,
                action_digest,
                vec![command_digest, root_digest, leaf_digest],
            ));
        }
        let (_, live_action, live_records) = &stored[0];
        ac.update(
            live_action,
            &ActionResult {
                exit_code: 0,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        prune(
            dir.path(),
            PruneOptions {
                grace_window: Duration::ZERO,
                dry_run: false,
            },
        )
        .await
        .unwrap();

        assert!(cas.contains(live_action).await.unwrap());
        for digest in live_records {
            assert!(cas.contains(digest).await.unwrap(), "{digest}");
        }
        let (_, orphan_action, orphan_records) = &stored[1];
        assert!(!cas.contains(orphan_action).await.unwrap());
        for digest in orphan_records {
            assert!(!cas.contains(digest).await.unwrap(), "{digest}");
        }
    }

    /// Garbage collection under a size budget removes what was used least
    /// recently, not what was written first. Entry 1 is the older write and
    /// was hit just now; entry 2 was written later and never used since.
    #[tokio::test]
    async fn gc_by_size_keeps_the_entry_that_was_used_most_recently() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let mut actions = Vec::new();
        for (name, fill) in [("act-used", b'a'), ("act-idle", b'b')] {
            let blob = cas.put_bytes(&vec![fill; 2048]).await.unwrap();
            let action = Digest::of_bytes(name.as_bytes());
            ac.update(
                &action,
                &ActionResult {
                    exit_code: 0,
                    output_files: vec![OutputFile {
                        path: format!("{name}.bin"),
                        digest: blob,
                        is_executable: false,
                    }],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            actions.push(action);
        }
        let [used, idle] = &actions[..] else {
            unreachable!("two actions were recorded");
        };
        for (action, age) in [(used, 72), (idle, 48)] {
            let path = ac.entry_path(action).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_hours(age))
                .unwrap();
        }

        assert!(ac.lookup(used).await.unwrap().is_some());

        let report = gc(
            dir.path(),
            GcOptions {
                max_bytes: Some(2500),
                max_age: None,
                grace_window: Duration::ZERO,
                dry_run: false,
                time_limit: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(report.actions_removed, 1);
        assert!(
            ac.entry_path(used).unwrap().exists(),
            "the entry that was just hit must survive"
        );
        assert!(
            !ac.entry_path(idle).unwrap().exists(),
            "the entry nobody used must be the one evicted"
        );
    }

    /// An age limit counts from the last use, so an entry that is hit every
    /// day is never old enough to evict however long ago it was recorded.
    #[tokio::test]
    async fn gc_by_age_spares_an_entry_that_was_used_recently() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let blob = cas.put_bytes(b"installed dependencies").await.unwrap();
        let action = Digest::of_bytes(b"act-install");
        ac.update(
            &action,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "deps.bin".into(),
                    digest: blob,
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        File::options()
            .write(true)
            .open(ac.entry_path(&action).unwrap())
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_hours(31 * 24))
            .unwrap();

        assert!(ac.lookup(&action).await.unwrap().is_some());

        let report = gc(
            dir.path(),
            GcOptions {
                max_bytes: None,
                max_age: Some(Duration::from_hours(30 * 24)),
                grace_window: Duration::ZERO,
                dry_run: false,
                time_limit: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(report.actions_removed, 0);
        assert!(ac.lookup(&action).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn gc_enforces_max_bytes_and_supports_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let blob1 = cas.put_bytes(&vec![b'a'; 2048]).await.unwrap();
        let blob2 = cas.put_bytes(&vec![b'b'; 2048]).await.unwrap();
        let act1 = Digest::of_bytes(b"act-1");
        let act2 = Digest::of_bytes(b"act-2");

        ac.update(
            &act1,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "a.bin".into(),
                    digest: blob1.clone(),
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        ac.update(
            &act2,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "b.bin".into(),
                    digest: blob2.clone(),
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let dry = gc(
            dir.path(),
            GcOptions {
                max_bytes: Some(2500),
                max_age: None,
                grace_window: Duration::ZERO,
                dry_run: true,
                time_limit: None,
            },
        )
        .await
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.actions_removed, 1);
        assert_eq!(dry.blobs_removed, 1);
        // Dry run must not delete anything.
        assert_eq!(stats(dir.path()).unwrap().action_entries, 2);

        let actual = gc(
            dir.path(),
            GcOptions {
                max_bytes: Some(2500),
                max_age: None,
                grace_window: Duration::ZERO,
                dry_run: false,
                time_limit: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(actual.actions_removed, 1);
        assert_eq!(actual.blobs_removed, 1);
        let after = stats(dir.path()).unwrap();
        assert_eq!(after.action_entries, 1);
        assert_eq!(after.cas_blobs, 1);
        assert!(verify(dir.path()).await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn verify_and_repair_cleans_corrupt_blobs_and_newly_dangling_actions() {
        let dir = tempfile::tempdir().unwrap();
        let cas = LocalCas::open(dir.path()).unwrap();
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let blob = cas.put_bytes(b"good-content").await.unwrap();
        let action_digest = Digest::of_bytes(b"action-referencing-corrupt");
        ac.update(
            &action_digest,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "out.txt".into(),
                    digest: blob.clone(),
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Corrupt the blob after writing the action entry.
        crate::cas::tests_support::overwrite(&cas.blob_path(&blob).unwrap(), b"corrupted");

        let repair = verify_and_repair(dir.path()).await.unwrap();
        assert_eq!(repair.blobs_removed, 1);
        assert_eq!(repair.actions_removed, 1);
        // Cache must now be completely clean and healthy.
        assert!(verify(dir.path()).await.unwrap().is_ok());
    }

    /// Three action entries, two of which name the same blob, all long unused.
    async fn seed_old_entries(root: &Path) -> Vec<Digest> {
        let cas = LocalCas::open(root).unwrap();
        let ac = LocalActionCache::open(root).unwrap();
        let shared = cas.put_bytes(b"shared by two entries").await.unwrap();
        let only_second = cas.put_bytes(b"only the second entry").await.unwrap();
        let only_third = cas.put_bytes(b"only the third entry").await.unwrap();
        let mut actions = Vec::new();
        for (name, blobs) in [
            ("first", vec![shared.clone()]),
            ("second", vec![shared, only_second]),
            ("third", vec![only_third]),
        ] {
            let action = Digest::of_bytes(name.as_bytes());
            ac.update(
                &action,
                &ActionResult {
                    exit_code: 0,
                    output_files: blobs
                        .into_iter()
                        .enumerate()
                        .map(|(index, digest)| OutputFile {
                            path: format!("{name}-{index}"),
                            digest,
                            is_executable: false,
                        })
                        .collect(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            actions.push(action);
        }
        // Blobs are read-only, and setting a time needs no write access.
        let long_ago = SystemTime::now() - Duration::from_hours(24 * 40);
        let entries = actions.iter().map(|action| ac.entry_path(action).unwrap());
        let blobs = collect_sharded_entries(&root.join("cas").join("sha256"))
            .unwrap()
            .into_iter()
            .map(|(_, path)| path);
        for path in entries.chain(blobs) {
            File::open(path).unwrap().set_modified(long_ago).unwrap();
        }
        actions
    }

    fn age_only(max_age: Duration) -> GcOptions {
        GcOptions {
            max_bytes: None,
            max_age: Some(max_age),
            grace_window: Duration::ZERO,
            dry_run: false,
            time_limit: None,
        }
    }

    #[tokio::test]
    async fn a_pass_that_cannot_finish_its_scan_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let actions = seed_old_entries(dir.path()).await;
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let report = gc_until(
            dir.path(),
            age_only(Duration::from_hours(24)),
            Deadline::Checks(std::sync::atomic::AtomicUsize::new(2)),
        )
        .await
        .unwrap();

        assert_eq!(report.stopped, Some(GcStop::Scanning));
        assert_eq!(report.total_bytes_freed(), 0);
        for action in &actions {
            assert!(ac.entry_path(action).unwrap().exists());
        }
    }

    /// Stop the pass after every possible number of checks, which ends it
    /// between every two deletions. Whatever it left must still verify: no
    /// surviving entry names a missing blob. A pass that is later allowed to
    /// finish removes the rest.
    #[tokio::test]
    async fn a_pass_stopped_between_any_two_deletions_leaves_a_cache_that_verifies() {
        let mut finished_unstopped = false;
        for checks in 0..40 {
            let dir = tempfile::tempdir().unwrap();
            seed_old_entries(dir.path()).await;

            let report = gc_until(
                dir.path(),
                age_only(Duration::from_hours(24)),
                Deadline::Checks(std::sync::atomic::AtomicUsize::new(checks)),
            )
            .await
            .unwrap();

            let verified = verify(dir.path()).await.unwrap();
            assert!(
                verified.is_ok(),
                "after stopping at check {checks} ({:?}): {verified:?}",
                report.stopped
            );
            if report.stopped.is_none() {
                finished_unstopped = true;
                assert_eq!(report.actions_removed, 3, "checks={checks}");
                assert_eq!(report.blobs_removed, 3, "checks={checks}");
            }

            let rest = gc(dir.path(), age_only(Duration::from_hours(24)))
                .await
                .unwrap();
            assert!(rest.stopped.is_none());
            let stats = stats(dir.path()).unwrap();
            assert_eq!(
                (stats.action_entries, stats.cas_blobs),
                (0, 0),
                "checks={checks}"
            );
        }
        assert!(
            finished_unstopped,
            "the loop must reach a pass that finishes"
        );
    }

    #[tokio::test]
    async fn a_dry_run_ignores_the_time_limit() {
        let dir = tempfile::tempdir().unwrap();
        seed_old_entries(dir.path()).await;

        let report = gc(
            dir.path(),
            GcOptions {
                dry_run: true,
                time_limit: Some(Duration::ZERO),
                ..age_only(Duration::from_hours(24))
            },
        )
        .await
        .unwrap();

        assert!(report.stopped.is_none());
        assert_eq!(report.actions_removed, 3);
    }
}
