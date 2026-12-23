//! The automatic cache budget of a `cuenv task` or `cuenv ci` run: where the
//! limits come from, and when the cleanup runs.
//!
//! The cleanup itself, and the rules that keep it safe and short, are in
//! [`cuenv_cas::budget`]. This module decides *whether and with what*:
//!
//! - **Off unless configured.** With no limit set there is no I/O at all.
//! - **The environment wins.** `CUENV_CACHE_MAX_SIZE` and `CUENV_CACHE_MAX_AGE`
//!   are authoritative.
//! - **A project's `cache.local` limits count only against a cache of its own.**
//!   The per-user cache is one directory shared by every project, so one
//!   project's `maxSize: "1GiB"` would trim what all the others cached. The
//!   limits apply when `CUENV_CACHE_DIR` names a directory, which is how a
//!   project (or its CI) gets a cache of its own.
//! - **After the work.** A run that uses the cache [notes it](note_cache_use);
//!   the command then calls [`run_noted`] once its output is printed and its
//!   exit status decided. Nothing here can change either: every failure is a
//!   warning.

use cuenv_cas::GcStop;
use cuenv_cas::budget::{self, BudgetPass, CacheBudget};
use cuenv_core::manifest::LocalCache;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Environment variable holding the size limit, such as `20GiB`.
pub const MAX_SIZE_VARIABLE: &str = "CUENV_CACHE_MAX_SIZE";

/// Environment variable holding the age limit, such as `30d`.
pub const MAX_AGE_VARIABLE: &str = "CUENV_CACHE_MAX_AGE";

/// Whether a cache directory belongs to the project or is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheOwnership {
    /// The per-user cache every project shares.
    Shared,
    /// A directory named by `CUENV_CACHE_DIR`.
    Dedicated,
}

impl CacheOwnership {
    /// What the current environment says about the cache directory.
    #[must_use]
    pub fn from_environment() -> Self {
        if std::env::var_os("CUENV_CACHE_DIR").is_some_and(|dir| !dir.is_empty()) {
            Self::Dedicated
        } else {
            Self::Shared
        }
    }
}

/// Where a limit came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    /// `CUENV_CACHE_MAX_SIZE` or `CUENV_CACHE_MAX_AGE`.
    Environment,
    /// The project's `cache.local`.
    Project,
}

/// What a run enforces, and what it ignored or could not read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedBudget {
    /// The limits that apply.
    pub budget: CacheBudget,
    /// Where the size limit came from, when there is one.
    pub max_size_source: Option<LimitSource>,
    /// Where the age limit came from, when there is one.
    pub max_age_source: Option<LimitSource>,
    /// True when the project set a limit that does not apply because the cache
    /// is shared and the environment does not set it.
    pub project_limit_ignored: bool,
    /// Values that could not be read. The limit they were meant for is unset.
    pub problems: Vec<String>,
}

/// The raw settings a budget is resolved from.
#[derive(Debug, Clone, Default)]
pub struct BudgetInputs<'project> {
    /// `CUENV_CACHE_MAX_SIZE`.
    pub env_max_size: Option<String>,
    /// `CUENV_CACHE_MAX_AGE`.
    pub env_max_age: Option<String>,
    /// The project's `cache.local`.
    pub project: Option<&'project LocalCache>,
}

impl<'project> BudgetInputs<'project> {
    /// The environment of this process, and the project's settings.
    #[must_use]
    pub fn from_environment(project: Option<&'project LocalCache>) -> Self {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            env_max_size: read(MAX_SIZE_VARIABLE),
            env_max_age: read(MAX_AGE_VARIABLE),
            project,
        }
    }
}

/// Decide the limits of a run against a cache with the given ownership.
#[must_use]
pub fn resolve(inputs: &BudgetInputs<'_>, ownership: CacheOwnership) -> ResolvedBudget {
    let mut resolved = ResolvedBudget::default();
    let project_size = inputs.project.and_then(|local| local.max_size.as_deref());
    let project_age = inputs.project.and_then(|local| local.max_age.as_deref());

    let size = pick(inputs.env_max_size.as_deref(), project_size, ownership);
    resolved.project_limit_ignored |= size.project_ignored;
    resolved.budget.max_bytes = size.value.and_then(|raw| {
        parse_into(
            budget::parse_byte_size(raw),
            size.source,
            &mut resolved.problems,
        )
    });
    resolved.max_size_source = resolved.budget.max_bytes.and(size.source);

    let age = pick(inputs.env_max_age.as_deref(), project_age, ownership);
    resolved.project_limit_ignored |= age.project_ignored;
    resolved.budget.max_age = age.value.and_then(|raw| {
        parse_into(
            budget::parse_duration(raw),
            age.source,
            &mut resolved.problems,
        )
    });
    resolved.max_age_source = resolved.budget.max_age.and(age.source);
    resolved
}

/// One limit as the environment, the project and the cache's ownership leave it.
struct Picked<'value> {
    value: Option<&'value str>,
    source: Option<LimitSource>,
    /// The project set it, but the cache is shared and the environment did not.
    project_ignored: bool,
}

fn pick<'value>(
    environment: Option<&'value str>,
    project: Option<&'value str>,
    ownership: CacheOwnership,
) -> Picked<'value> {
    let (value, source, project_ignored) = match (environment, project, ownership) {
        (Some(value), _, _) => (Some(value), Some(LimitSource::Environment), false),
        (None, Some(value), CacheOwnership::Dedicated) => {
            (Some(value), Some(LimitSource::Project), false)
        }
        (None, Some(_), CacheOwnership::Shared) => (None, None, true),
        (None, None, _) => (None, None, false),
    };
    Picked {
        value,
        source,
        project_ignored,
    }
}

fn parse_into<T>(
    parsed: cuenv_cas::Result<T>,
    source: Option<LimitSource>,
    problems: &mut Vec<String>,
) -> Option<T> {
    match parsed {
        Ok(value) => Some(value),
        Err(error) => {
            let origin = match source {
                Some(LimitSource::Environment) => "the environment",
                Some(LimitSource::Project) | None => "the project's cache.local",
            };
            problems.push(format!("{error} (from {origin})"));
            None
        }
    }
}

struct Noted {
    root: PathBuf,
    project: Option<LocalCache>,
}

/// What this process used the cache for, for [`run_noted`] to act on.
///
/// A process holds one cache root, so this is a single slot rather than a
/// parameter threaded through every layer between the task executor and the
/// command's exit.
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// Record that this run uses the cache under `root`, and the project's
/// `cache.local` settings if it has any.
///
/// The first root wins; later calls only fill in project settings that were
/// missing. Costs one lock and a clone of two optional strings.
pub fn note_cache_use(root: &Path, project: Option<&LocalCache>) {
    let mut noted = NOTED.lock().unwrap_or_else(PoisonError::into_inner);
    match noted.as_mut() {
        Some(existing) => {
            if existing.project.is_none() {
                existing.project = project.cloned();
            }
        }
        None => {
            *noted = Some(Noted {
                root: root.to_path_buf(),
                project: project.cloned(),
            });
        }
    }
}

/// Run the cleanup for the cache this process noted, if a limit is set and a
/// pass is due. Never fails: what goes wrong is logged.
pub async fn run_noted() {
    let noted = NOTED.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(Noted { root, project }) = noted else {
        return;
    };
    run_for(
        &root,
        &BudgetInputs::from_environment(project.as_ref()),
        CacheOwnership::from_environment(),
    )
    .await;
}

async fn run_for(root: &Path, inputs: &BudgetInputs<'_>, ownership: CacheOwnership) {
    let resolved = resolve(inputs, ownership);
    for problem in &resolved.problems {
        tracing::warn!(%problem, "ignoring a cache limit it could not read");
    }
    match budget::enforce(root, &resolved.budget).await {
        Ok(BudgetPass::NotConfigured | BudgetPass::NotDue) => {}
        Ok(BudgetPass::Busy) => {
            tracing::debug!("cache cleanup skipped: the cache is in use; it runs on a later run");
        }
        Ok(BudgetPass::Ran(report)) => match report.stopped {
            None => tracing::info!(
                freed_bytes = report.total_bytes_freed(),
                actions_removed = report.actions_removed,
                blobs_removed = report.blobs_removed,
                "cache cleanup finished"
            ),
            Some(GcStop::Deleting) => tracing::info!(
                freed_bytes = report.total_bytes_freed(),
                "cache cleanup stopped at its time limit and continues within the hour; \
                 `cuenv cache gc` finishes it now"
            ),
            Some(GcStop::Scanning) => tracing::warn!(
                limit_secs = budget::PASS_TIME_LIMIT.as_secs(),
                "the cache is too large to read within the cleanup time limit, so nothing was \
                 removed; run `cuenv cache gc` to trim it"
            ),
        },
        Err(error) => tracing::warn!(%error, "cache cleanup failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn project(size: Option<&str>, age: Option<&str>) -> LocalCache {
        LocalCache {
            max_size: size.map(str::to_owned),
            max_age: age.map(str::to_owned),
        }
    }

    fn inputs<'project>(
        size: Option<&str>,
        age: Option<&str>,
        project: Option<&'project LocalCache>,
    ) -> BudgetInputs<'project> {
        BudgetInputs {
            env_max_size: size.map(str::to_owned),
            env_max_age: age.map(str::to_owned),
            project,
        }
    }

    #[test]
    fn nothing_set_means_nothing_to_enforce() {
        let resolved = resolve(&inputs(None, None, None), CacheOwnership::Shared);
        assert!(resolved.budget.is_unset());
        assert_eq!(resolved.problems, Vec::<String>::new());
        assert!(!resolved.project_limit_ignored);
    }

    #[test]
    fn the_environment_sets_both_limits() {
        let resolved = resolve(
            &inputs(Some("20GiB"), Some("30d"), None),
            CacheOwnership::Shared,
        );
        assert_eq!(resolved.budget.max_bytes, Some(20 * 1024 * 1024 * 1024));
        assert_eq!(resolved.budget.max_age, Some(Duration::from_hours(30 * 24)));
        assert_eq!(resolved.max_size_source, Some(LimitSource::Environment));
        assert_eq!(resolved.max_age_source, Some(LimitSource::Environment));
    }

    #[test]
    fn a_project_limit_is_ignored_against_the_shared_cache() {
        let local = project(Some("1GiB"), Some("7d"));
        let resolved = resolve(&inputs(None, None, Some(&local)), CacheOwnership::Shared);
        assert!(resolved.budget.is_unset());
        assert!(resolved.project_limit_ignored);
    }

    #[test]
    fn a_project_limit_applies_to_a_cache_of_its_own() {
        let local = project(Some("1GiB"), Some("7d"));
        let resolved = resolve(&inputs(None, None, Some(&local)), CacheOwnership::Dedicated);
        assert_eq!(resolved.budget.max_bytes, Some(1024 * 1024 * 1024));
        assert_eq!(resolved.budget.max_age, Some(Duration::from_hours(7 * 24)));
        assert_eq!(resolved.max_size_source, Some(LimitSource::Project));
        assert!(!resolved.project_limit_ignored);
    }

    #[test]
    fn the_environment_beats_the_project_limit_by_limit() {
        let local = project(Some("1GiB"), Some("7d"));
        let resolved = resolve(
            &inputs(Some("5GiB"), None, Some(&local)),
            CacheOwnership::Dedicated,
        );
        assert_eq!(resolved.budget.max_bytes, Some(5 * 1024 * 1024 * 1024));
        assert_eq!(resolved.max_size_source, Some(LimitSource::Environment));
        assert_eq!(resolved.budget.max_age, Some(Duration::from_hours(7 * 24)));
        assert_eq!(resolved.max_age_source, Some(LimitSource::Project));
    }

    #[test]
    fn a_value_that_cannot_be_read_unsets_only_its_limit() {
        let resolved = resolve(
            &inputs(Some("lots"), Some("30d"), None),
            CacheOwnership::Shared,
        );
        assert_eq!(resolved.budget.max_bytes, None);
        assert_eq!(resolved.max_size_source, None);
        assert_eq!(resolved.budget.max_age, Some(Duration::from_hours(30 * 24)));
        assert_eq!(resolved.problems.len(), 1);
        assert!(
            resolved.problems[0].contains("the environment"),
            "{:?}",
            resolved.problems
        );
    }

    /// A cache holding one action entry that nobody has used for 40 days.
    async fn cache_with_an_old_entry(root: &Path) -> std::path::PathBuf {
        use cuenv_cas::message::{ActionResult, OutputFile};
        use cuenv_cas::{ActionCache, Cas, Digest, LocalActionCache, LocalCas};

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
        let entry = ac.entry_path(&action).unwrap();
        let long_ago = std::time::SystemTime::now() - Duration::from_hours(24 * 40);
        // Blobs are read-only, and setting a time needs no write access.
        for path in [&entry, &blob_path] {
            std::fs::File::open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        entry
    }

    #[tokio::test]
    async fn the_environment_limits_trim_the_cache_after_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let entry = cache_with_an_old_entry(dir.path()).await;

        run_for(
            dir.path(),
            &inputs(None, Some("30d"), None),
            CacheOwnership::Shared,
        )
        .await;

        assert!(!entry.exists(), "an entry unused for 40 days is over 30d");
    }

    #[tokio::test]
    async fn a_project_limit_never_trims_the_shared_cache() {
        let dir = tempfile::tempdir().unwrap();
        let entry = cache_with_an_old_entry(dir.path()).await;
        let local = project(Some("1B"), Some("1d"));

        run_for(
            dir.path(),
            &inputs(None, None, Some(&local)),
            CacheOwnership::Shared,
        )
        .await;

        assert!(
            entry.exists(),
            "one project's limit must not trim every project's cache"
        );
        assert!(
            !dir.path().join(".budget-pass").exists(),
            "with nothing to enforce nothing is recorded"
        );
    }

    #[tokio::test]
    async fn a_project_limit_trims_a_cache_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let entry = cache_with_an_old_entry(dir.path()).await;
        let local = project(None, Some("30d"));

        run_for(
            dir.path(),
            &inputs(None, None, Some(&local)),
            CacheOwnership::Dedicated,
        )
        .await;

        assert!(!entry.exists());
    }

    #[tokio::test]
    async fn a_limit_it_cannot_read_leaves_the_cache_alone_and_does_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let entry = cache_with_an_old_entry(dir.path()).await;

        run_for(
            dir.path(),
            &inputs(Some("plenty"), Some("soon"), None),
            CacheOwnership::Shared,
        )
        .await;

        assert!(entry.exists());
    }

    #[test]
    fn ownership_follows_cuenv_cache_dir() {
        temp_env::with_var("CUENV_CACHE_DIR", Some("/some/where"), || {
            assert_eq!(
                CacheOwnership::from_environment(),
                CacheOwnership::Dedicated
            );
        });
        temp_env::with_var("CUENV_CACHE_DIR", Some(""), || {
            assert_eq!(CacheOwnership::from_environment(), CacheOwnership::Shared);
        });
        temp_env::with_var_unset("CUENV_CACHE_DIR", || {
            assert_eq!(CacheOwnership::from_environment(), CacheOwnership::Shared);
        });
    }

    #[test]
    fn the_environment_variables_are_read_trimmed_and_blank_means_unset() {
        temp_env::with_vars(
            [
                (MAX_SIZE_VARIABLE, Some("  8GiB ")),
                (MAX_AGE_VARIABLE, Some("   ")),
            ],
            || {
                let read = BudgetInputs::from_environment(None);
                assert_eq!(read.env_max_size.as_deref(), Some("8GiB"));
                assert_eq!(read.env_max_age, None);
            },
        );
    }
}
