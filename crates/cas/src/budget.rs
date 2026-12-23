//! The automatic cache budget: trim the local cache to a size and an age, at
//! most once a day, within a few seconds.
//!
//! [`enforce`] is what `cuenv task` and `cuenv ci` call after they finish. It
//! is a function of the cache directory and a [`CacheBudget`] alone; where the
//! budget comes from (environment, project) is the caller's business.
//!
//! The cost when nothing is due is one `stat` of the stamp file
//! (`.budget-pass`); with no budget set it is no I/O at all.
//!
//! A pass is [`maintenance::gc`] with [`PASS_TIME_LIMIT`] for the whole pass,
//! so a task's exit never waits longer than that. A pass that stops at the
//! limit while deleting is tried again an hour later instead of a day later,
//! so a cache far over its budget catches up over a few runs. A pass that
//! cannot finish even reading the cache in the limit is not retried for a day:
//! it would read the same cache and stop at the same place.
//!
//! Safety comes from [`maintenance::gc`]: it takes the exclusive cache lock
//! without waiting (a busy cache means "try the next run", [`BudgetPass::Busy`]),
//! and it deletes blobs only after the action entries that named them, so a
//! pass cut off anywhere leaves a cache that still verifies.
//! `specs/quint/cache_maintenance.qnt` models the passes and the cut-offs.

use crate::error::{Error, Result};
use crate::maintenance::{self, DEFAULT_GC_GRACE_WINDOW, GcOptions, GcReport, GcStop};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long after a pass the next one is due.
pub const PASS_INTERVAL: Duration = Duration::from_hours(24);

/// How long after a pass that stopped while deleting the next one is due.
pub const RETRY_INTERVAL: Duration = Duration::from_hours(1);

/// The longest a pass takes, from taking the cache lock to releasing it.
pub const PASS_TIME_LIMIT: Duration = Duration::from_secs(5);

const STAMP_FILE: &str = ".budget-pass";

/// What the cache is trimmed to. Unset limits do not apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheBudget {
    /// The most the action entries and blobs may take, in bytes.
    pub max_bytes: Option<u64>,
    /// The longest an action entry is kept without being used.
    pub max_age: Option<Duration>,
}

impl CacheBudget {
    /// True when neither limit is set, so there is nothing to enforce.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        self.max_bytes.is_none() && self.max_age.is_none()
    }
}

/// What [`enforce`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetPass {
    /// No limit is set; nothing was read.
    NotConfigured,
    /// The last pass is too recent, or there is no cache yet.
    NotDue,
    /// Something is using the cache; the pass waits for a later run.
    Busy,
    /// A pass ran.
    Ran(GcReport),
}

/// How the last pass ended, as recorded in the stamp file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastPass {
    /// When it ran.
    pub at: SystemTime,
    /// Where it stopped at the time limit, if it did.
    pub stopped: Option<GcStop>,
    /// Bytes it freed.
    pub bytes_freed: u64,
}

fn stamp_path(root: &Path) -> PathBuf {
    root.join(STAMP_FILE)
}

/// Trim the cache under `root` to `budget` if a pass is due.
///
/// # Errors
///
/// Returns an error if the cache cannot be read or deleted from, or the pass
/// cannot be recorded. A busy cache is not an error: it is [`BudgetPass::Busy`].
pub async fn enforce(root: &Path, budget: &CacheBudget) -> Result<BudgetPass> {
    enforce_with(root, budget, PASS_TIME_LIMIT).await
}

async fn enforce_with(
    root: &Path,
    budget: &CacheBudget,
    time_limit: Duration,
) -> Result<BudgetPass> {
    if budget.is_unset() {
        return Ok(BudgetPass::NotConfigured);
    }
    let now = SystemTime::now();
    if !is_due(root, now) || !root.is_dir() {
        return Ok(BudgetPass::NotDue);
    }

    let report = match maintenance::gc(
        root,
        GcOptions {
            max_bytes: budget.max_bytes,
            max_age: budget.max_age,
            grace_window: DEFAULT_GC_GRACE_WINDOW,
            dry_run: false,
            time_limit: Some(time_limit),
        },
    )
    .await
    {
        Ok(report) => report,
        Err(Error::Busy { .. }) => return Ok(BudgetPass::Busy),
        Err(error) => return Err(error),
    };
    record_pass(root, &report, now)?;
    Ok(BudgetPass::Ran(report))
}

/// True when the stamp is missing or old enough, or cannot be read.
fn is_due(root: &Path, now: SystemTime) -> bool {
    let Ok(stamped) = fs::metadata(stamp_path(root)).and_then(|meta| meta.modified()) else {
        return true;
    };
    // A stamp from the future (the clock moved back) is due: the pass that
    // runs rewrites it.
    now.duration_since(stamped)
        .map_or(true, |age| age >= PASS_INTERVAL)
}

/// Write the stamp for a pass that ended at `now`.
///
/// The file's modification time says when the next pass is due: `now` for a
/// pass that did what it set out to do or could not (the next is a day away),
/// and a day less an hour earlier for one that stopped while deleting (the
/// next is an hour away). The content is what `cuenv cache stats` reports.
fn record_pass(root: &Path, report: &GcReport, now: SystemTime) -> Result<()> {
    let path = stamp_path(root);
    let outcome = match report.stopped {
        None => "complete",
        Some(GcStop::Scanning) => "scanning",
        Some(GcStop::Deleting) => "deleting",
    };
    let seconds = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let content = format!("{seconds} {outcome} {}\n", report.total_bytes_freed());
    fs::write(&path, content).map_err(|e| Error::io(e, &path, "write budget stamp"))?;

    let due_in = if report.stopped == Some(GcStop::Deleting) {
        RETRY_INTERVAL
    } else {
        PASS_INTERVAL
    };
    let scheduled = now
        .checked_sub(PASS_INTERVAL.saturating_sub(due_in))
        .unwrap_or(now);
    File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(scheduled))
        .map_err(|e| Error::io(e, &path, "schedule budget pass"))
}

/// How the last automatic pass ended, or `None` when there has not been one.
#[must_use]
pub fn last_pass(root: &Path) -> Option<LastPass> {
    let content = fs::read_to_string(stamp_path(root)).ok()?;
    let mut fields = content.split_whitespace();
    let seconds: u64 = fields.next()?.parse().ok()?;
    let stopped = match fields.next()? {
        "complete" => None,
        "scanning" => Some(GcStop::Scanning),
        "deleting" => Some(GcStop::Deleting),
        _ => return None,
    };
    let bytes_freed = fields.next()?.parse().ok()?;
    Some(LastPass {
        at: UNIX_EPOCH + Duration::from_secs(seconds),
        stopped,
        bytes_freed,
    })
}

/// Parse a byte size such as `20GiB`, `500M` or `1024`.
///
/// # Errors
///
/// Returns an error for an empty string, a missing number, an unknown unit or
/// a size that does not fit in 64 bits.
pub fn parse_byte_size(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::configuration("byte size must not be empty"));
    }
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_str, unit_str) = trimmed.split_at(split);
    let value: u64 = num_str
        .parse()
        .map_err(|_| Error::configuration(format!("invalid byte size '{raw}'")))?;
    let multiplier: u64 = match unit_str.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => {
            return Err(Error::configuration(format!(
                "unsupported byte size unit in '{raw}' (expected B, K, M, G, or T)"
            )));
        }
    };
    value
        .checked_mul(multiplier)
        .ok_or_else(|| Error::configuration(format!("byte size '{raw}' overflows u64")))
}

/// Parse a duration such as `30d`, `24h` or `2w`.
///
/// # Errors
///
/// Returns an error for an empty string, a missing number or an unknown unit.
pub fn parse_duration(raw: &str) -> Result<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::configuration("duration must not be empty"));
    }
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_str, unit_str) = trimmed.split_at(split);
    let value: u64 = num_str
        .parse()
        .map_err(|_| Error::configuration(format!("invalid duration '{raw}'")))?;
    let seconds: u64 = match unit_str.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" => value,
        "m" | "min" | "mins" => value.saturating_mul(60),
        "h" | "hr" | "hrs" => value.saturating_mul(60 * 60),
        "d" | "day" | "days" => value.saturating_mul(24 * 60 * 60),
        "w" | "week" | "weeks" => value.saturating_mul(7 * 24 * 60 * 60),
        _ => {
            return Err(Error::configuration(format!(
                "unsupported duration unit in '{raw}' (expected s, m, h, d, or w)"
            )));
        }
    };
    Ok(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action_cache::{ActionCache, LocalActionCache};
    use crate::cas::{Cas, LocalCas};
    use crate::digest::Digest;
    use crate::maintenance::CacheUseGuard;
    use crate::message::{ActionResult, OutputFile};

    fn budget_of_a_day() -> CacheBudget {
        CacheBudget {
            max_bytes: None,
            max_age: Some(Duration::from_hours(24)),
        }
    }

    /// One action entry, unused for 40 days, with its blob.
    async fn seed_old_entry(root: &Path) -> Digest {
        let cas = LocalCas::open(root).unwrap();
        let ac = LocalActionCache::open(root).unwrap();
        let blob = cas.put_bytes(b"an old result").await.unwrap();
        let blob_path = cas.blob_path(&blob).unwrap();
        let action = Digest::of_bytes(b"an old action");
        ac.update(
            &action,
            &ActionResult {
                exit_code: 0,
                output_files: vec![OutputFile {
                    path: "out".to_owned(),
                    digest: blob,
                    is_executable: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let long_ago = SystemTime::now() - Duration::from_hours(24 * 40);
        for path in [ac.entry_path(&action).unwrap(), blob_path] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        action
    }

    #[tokio::test]
    async fn with_no_limit_set_nothing_is_read_or_written() {
        let dir = tempfile::tempdir().unwrap();
        seed_old_entry(dir.path()).await;

        let pass = enforce(dir.path(), &CacheBudget::default()).await.unwrap();

        assert_eq!(pass, BudgetPass::NotConfigured);
        assert!(!stamp_path(dir.path()).exists());
    }

    #[tokio::test]
    async fn a_missing_cache_is_not_created_by_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("no-cache-here");

        let pass = enforce(&root, &budget_of_a_day()).await.unwrap();

        assert_eq!(pass, BudgetPass::NotDue);
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn a_due_pass_trims_the_cache_and_a_second_run_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let action = seed_old_entry(dir.path()).await;
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let BudgetPass::Ran(report) = enforce(dir.path(), &budget_of_a_day()).await.unwrap() else {
            panic!("the first run must do the pass");
        };
        assert_eq!((report.actions_removed, report.blobs_removed), (1, 1));
        assert!(report.stopped.is_none());
        assert!(!ac.entry_path(&action).unwrap().exists());

        let again = enforce(dir.path(), &budget_of_a_day()).await.unwrap();
        assert_eq!(again, BudgetPass::NotDue);
        let last = last_pass(dir.path()).expect("the pass is recorded");
        assert_eq!(last.stopped, None);
        assert!(last.bytes_freed > 0);
    }

    #[tokio::test]
    async fn a_pass_is_due_again_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        seed_old_entry(dir.path()).await;
        enforce(dir.path(), &budget_of_a_day()).await.unwrap();

        let a_day_and_a_bit = SystemTime::now() - PASS_INTERVAL - Duration::from_secs(60);
        File::options()
            .write(true)
            .open(stamp_path(dir.path()))
            .unwrap()
            .set_modified(a_day_and_a_bit)
            .unwrap();

        let pass = enforce(dir.path(), &budget_of_a_day()).await.unwrap();
        assert!(matches!(pass, BudgetPass::Ran(_)), "{pass:?}");
    }

    #[tokio::test]
    async fn a_busy_cache_skips_the_pass_without_stamping_it() {
        let dir = tempfile::tempdir().unwrap();
        let action = seed_old_entry(dir.path()).await;
        let ac = LocalActionCache::open(dir.path()).unwrap();
        let transaction = CacheUseGuard::acquire(dir.path()).unwrap();

        let pass = enforce(dir.path(), &budget_of_a_day()).await.unwrap();

        assert_eq!(pass, BudgetPass::Busy);
        assert!(
            !stamp_path(dir.path()).exists(),
            "a skipped pass is retried"
        );
        assert!(ac.entry_path(&action).unwrap().exists());
        drop(transaction);
        let pass = enforce(dir.path(), &budget_of_a_day()).await.unwrap();
        assert!(matches!(pass, BudgetPass::Ran(_)), "{pass:?}");
    }

    #[tokio::test]
    async fn a_cache_too_big_to_read_in_the_limit_is_left_alone_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let action = seed_old_entry(dir.path()).await;
        let ac = LocalActionCache::open(dir.path()).unwrap();

        let pass = enforce_with(dir.path(), &budget_of_a_day(), Duration::ZERO)
            .await
            .unwrap();

        let BudgetPass::Ran(report) = pass else {
            panic!("the pass ran, and stopped");
        };
        assert_eq!(report.stopped, Some(GcStop::Scanning));
        assert!(ac.entry_path(&action).unwrap().exists());
        assert_eq!(
            enforce(dir.path(), &budget_of_a_day()).await.unwrap(),
            BudgetPass::NotDue,
            "it would stop at the same place, so it is not rescanned every run"
        );
        assert_eq!(
            last_pass(dir.path()).map(|last| last.stopped),
            Some(Some(GcStop::Scanning))
        );
    }

    #[test]
    fn a_pass_that_stopped_while_deleting_is_due_in_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let report = GcReport {
            stopped: Some(GcStop::Deleting),
            ..GcReport::default()
        };

        record_pass(dir.path(), &report, now).unwrap();

        assert!(!is_due(dir.path(), now + Duration::from_mins(59)));
        assert!(is_due(dir.path(), now + Duration::from_mins(61)));
        assert_eq!(
            last_pass(dir.path()).map(|last| last.stopped),
            Some(Some(GcStop::Deleting))
        );
    }

    #[test]
    fn a_finished_pass_is_due_in_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();

        record_pass(dir.path(), &GcReport::default(), now).unwrap();

        assert!(!is_due(dir.path(), now + Duration::from_hours(23)));
        assert!(is_due(dir.path(), now + Duration::from_hours(25)));
    }

    #[test]
    fn a_stamp_from_the_future_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        record_pass(
            dir.path(),
            &GcReport::default(),
            now + Duration::from_hours(48),
        )
        .unwrap();

        assert!(is_due(dir.path(), now));
    }

    #[test]
    fn sizes_and_durations_parse() {
        assert_eq!(parse_byte_size("20GiB").unwrap(), 20 * 1024 * 1024 * 1024);
        assert_eq!(parse_byte_size("500m").unwrap(), 500 * 1024 * 1024);
        assert_eq!(parse_byte_size("1024").unwrap(), 1024);
        assert!(parse_byte_size("").is_err());
        assert!(parse_byte_size("12 parsecs").is_err());
        assert!(parse_byte_size("99999999999T").is_err());
        assert_eq!(
            parse_duration("30d").unwrap(),
            Duration::from_hours(30 * 24)
        );
        assert_eq!(parse_duration("2w").unwrap(), Duration::from_hours(14 * 24));
        assert_eq!(parse_byte_size("512").unwrap(), 512);
        assert_eq!(parse_byte_size("2K").unwrap(), 2048);
        assert!(parse_byte_size("10X").is_err());
        assert_eq!(parse_duration("30s").unwrap().as_secs(), 30);
        assert_eq!(parse_duration("15m").unwrap().as_secs(), 900);
        assert_eq!(parse_duration("24h").unwrap().as_secs(), 86_400);
        assert!(parse_duration("7").is_err(), "a number needs a unit");
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("5y").is_err());
    }
}
