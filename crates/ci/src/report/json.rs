use super::PipelineReport;
use cuenv_core::Result;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

/// Writes the pipeline report to a JSON file
///
/// # Errors
/// Returns error if file creation or JSON serialization fails
pub fn write_report(report: &PipelineReport, path: &Path) -> Result<()> {
    let file = std::fs::File::create(path)?;
    serde_json::to_writer_pretty(file, report)
        .map_err(|e| cuenv_core::Error::io_with_path("write_report", path, e.into()))?;
    Ok(())
}

/// Atomically writes a pipeline report to `path`, refusing symlinks and
/// propagating every serialization, write, sync, and rename error.
///
/// Writes to a newly created temporary file in the same directory, flushes and
/// calls `sync_all`, re-verifies the destination is not a symlink, and renames
/// the temporary file into place.
///
/// # Errors
///
/// Returns an error if `path` is a symlink or directory, has an unwritable or
/// missing parent directory, or if serialization, writing, syncing, or
/// renaming fails.
pub fn write_report_strict_file(report: &PipelineReport, path: &Path) -> Result<()> {
    let file_name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| {
            cuenv_core::Error::configuration(format!(
                "Strict report destination '{}' must name a file",
                path.display()
            ))
        })?;

    ensure_destination_not_symlink_or_dir(path)?;

    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };

    let payload = serialize_report(report)?;
    let temp_path = parent.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));

    let write_result = (|| -> Result<()> {
        let mut temp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|err| {
                cuenv_core::Error::io_with_path(
                    "create strict report temporary file",
                    temp_path.clone(),
                    err,
                )
            })?;
        temp_file.write_all(&payload).map_err(|err| {
            cuenv_core::Error::io_with_path(
                "write strict report temporary file",
                temp_path.clone(),
                err,
            )
        })?;
        temp_file.flush().map_err(|err| {
            cuenv_core::Error::io_with_path(
                "flush strict report temporary file",
                temp_path.clone(),
                err,
            )
        })?;
        temp_file.sync_all().map_err(|err| {
            cuenv_core::Error::io_with_path(
                "sync strict report temporary file",
                temp_path.clone(),
                err,
            )
        })?;
        drop(temp_file);

        // Defense in depth against a symlink created after the initial check.
        ensure_destination_not_symlink_or_dir(path)?;

        std::fs::rename(&temp_path, path).map_err(|err| {
            cuenv_core::Error::io_with_path("rename strict report into place", path, err)
        })?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    write_result
}

/// Immediately harden an inherited report file descriptor (`--report-fd`) so
/// child processes spawned for CUE evaluation, hooks, or tasks cannot inherit
/// or inspect it.
///
/// Validates `fd >= 3`, checks the descriptor is open, sets `FD_CLOEXEC`, and
/// on Linux clears the process dumpable flag (`PR_SET_DUMPABLE=0`).
///
/// # Errors
///
/// Returns an error if `fd < 3`, the descriptor is invalid/closed, setting
/// `FD_CLOEXEC` fails, or clearing the dumpable flag fails on Linux.
#[cfg(unix)]
pub fn harden_report_fd(fd: i32) -> Result<()> {
    harden_inherited_fd(fd, InheritedFd::Report)
}

/// The inherited descriptors `cuenv ci` writes to.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum InheritedFd {
    /// `--report-fd`.
    Report,
    /// `--events-fd`.
    Events,
}

#[cfg(unix)]
impl InheritedFd {
    const fn flag(self) -> &'static str {
        match self {
            Self::Report => "--report-fd",
            Self::Events => "--events-fd",
        }
    }

    const fn what(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Events => "events",
        }
    }
}

#[cfg(unix)]
fn harden_inherited_fd(fd: i32, kind: InheritedFd) -> Result<()> {
    use std::os::fd::BorrowedFd;

    let flag = kind.flag();
    let what = kind.what();

    if fd < 3 {
        return Err(cuenv_core::Error::configuration(format!(
            "Invalid {flag} {fd}: file descriptor must be >= 3 (stdin/stdout/stderr 0..=2 are reserved)"
        )));
    }

    #[expect(
        unsafe_code,
        reason = "Validating and setting FD_CLOEXEC on an inherited raw file descriptor requires BorrowedFd::borrow_raw"
    )]
    // SAFETY: `fd >= 3` was checked above. `fcntl_getfd` / `fcntl_setfd` safely
    // return `EBADF` if the descriptor is closed and do not close or transfer
    // ownership of the descriptor.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };

    let flags = rustix::io::fcntl_getfd(borrowed).map_err(|err| {
        cuenv_core::Error::io(
            format!("inspect inherited {what} file descriptor {fd} given to {flag}"),
            err.into(),
        )
    })?;

    rustix::io::fcntl_setfd(borrowed, flags | rustix::io::FdFlags::CLOEXEC).map_err(|err| {
        cuenv_core::Error::io(
            format!("set FD_CLOEXEC on inherited {what} file descriptor {fd}"),
            err.into(),
        )
    })?;

    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(|err| {
            cuenv_core::Error::io(
                format!("set PR_SET_DUMPABLE=0 for {flag} hardening"),
                err.into(),
            )
        })?;

    Ok(())
}

/// Harden and take ownership of an inherited report file descriptor.
///
/// # Errors
///
/// Returns an error if [`harden_report_fd`] fails.
#[cfg(unix)]
pub fn prepare_strict_fd(fd: i32) -> Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};

    harden_report_fd(fd)?;

    #[expect(
        unsafe_code,
        reason = "Taking ownership of a validated inherited --report-fd requires OwnedFd::from_raw_fd"
    )]
    // SAFETY: `harden_report_fd` verified `fd >= 3` refers to an open file
    // descriptor, and the launcher transferred ownership of `--report-fd` to
    // this process so cuenv closes it after writing once (or on error exit).
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok(owned)
}

/// Harden and take ownership of the inherited descriptor `--events-fd` names,
/// which receives the run's events as JSON lines.
///
/// # Errors
///
/// Returns an error if the descriptor is below 3, closed, or cannot be hardened
/// the way [`harden_report_fd`] hardens a report descriptor.
#[cfg(unix)]
pub fn prepare_events_fd(fd: i32) -> Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};

    harden_inherited_fd(fd, InheritedFd::Events)?;

    #[expect(
        unsafe_code,
        reason = "Taking ownership of a validated inherited --events-fd requires OwnedFd::from_raw_fd"
    )]
    // SAFETY: `harden_inherited_fd` verified `fd >= 3` refers to an open file
    // descriptor, and the launcher transferred ownership of `--events-fd` to
    // this process, which closes it once the run's last event is written.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok(owned)
}

/// Write a pipeline report once to an owned report file descriptor, flush, and
/// close the descriptor.
///
/// # Errors
///
/// Returns an error if JSON serialization, writing, or flushing fails.
#[cfg(unix)]
pub fn write_report_strict_fd(report: &PipelineReport, fd: std::os::fd::OwnedFd) -> Result<()> {
    let payload = serialize_report(report)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(&payload)
        .map_err(|err| cuenv_core::Error::io("write strict report to file descriptor", err))?;
    file.flush()
        .map_err(|err| cuenv_core::Error::io("flush strict report file descriptor", err))?;
    drop(file);
    Ok(())
}

fn serialize_report(report: &PipelineReport) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(report).map_err(|err| {
        cuenv_core::Error::execution(format!(
            "Failed to serialize pipeline report as JSON: {err}"
        ))
    })
}

fn ensure_destination_not_symlink_or_dir(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(cuenv_core::Error::configuration(format!(
                    "Refusing to write strict report to symlink destination '{}'",
                    path.display()
                )));
            }
            if metadata.is_dir() {
                return Err(cuenv_core::Error::configuration(format!(
                    "Refusing to write strict report to directory destination '{}'",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(cuenv_core::Error::io_with_path(
            "inspect strict report destination",
            path,
            err,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{
        ContextReport, PipelineStatus, REPORT_SCHEMA_VERSION, ReportSelection, TaskReport,
        TaskStatus,
    };
    use chrono::Utc;
    use std::collections::{BTreeMap, HashMap};
    use std::error::Error;
    use tempfile::TempDir;

    type TestResult<T = ()> = std::result::Result<T, Box<dyn Error>>;

    fn create_test_report() -> PipelineReport {
        PipelineReport {
            schema_version: REPORT_SCHEMA_VERSION.to_string(),
            version: "0.21.4".to_string(),
            project: "test-project".to_string(),
            project_name: Some("test-project".to_string()),
            pipeline: "default".to_string(),
            selection: Some(ReportSelection::Executed),
            context: ContextReport {
                provider: "github".to_string(),
                event: "push".to_string(),
                ref_name: "refs/heads/main".to_string(),
                base_ref: None,
                base_sha: None,
                sha: "abc123".to_string(),
                changed_files: vec!["src/main.rs".to_string()],
                no_base: None,
                metadata: BTreeMap::new(),
            },
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: Some(1234),
            status: PipelineStatus::Success,
            annotations: HashMap::new(),
            tasks: vec![TaskReport {
                name: "build".to_string(),
                status: TaskStatus::Success,
                duration_ms: 500,
                exit_code: Some(0),
                inputs_matched: vec!["src/**/*.rs".to_string()],
                cache_key: Some("abc123".to_string()),
                outputs: vec!["target/release/binary".to_string()],
                captures: HashMap::new(),
            }],
        }
    }

    #[test]
    fn test_write_report_creates_valid_json() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let report = create_test_report();

        write_report(&report, &report_path)?;

        assert!(report_path.exists());
        let content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_eq!(parsed["schema_version"], "1");
        assert_eq!(parsed["version"], "0.21.4");
        assert_eq!(parsed["project"], "test-project");
        assert_eq!(parsed["project_name"], "test-project");
        assert_eq!(parsed["pipeline"], "default");
        assert_eq!(parsed["selection"], "executed");
        assert_eq!(parsed["status"], "success");
        Ok(())
    }

    #[test]
    fn test_pipeline_report_backwards_compatible_deserialization() -> TestResult {
        // Legacy report JSON lacking schema_version, project_name, selection, base_sha, metadata.
        let legacy = serde_json::json!({
            "version": "0.20.0",
            "project": "legacy-dir",
            "pipeline": "default",
            "context": {
                "provider": "github",
                "event": "push",
                "ref_name": "main",
                "base_ref": null,
                "sha": "1111111111111111111111111111111111111111",
                "changed_files": ["a.txt"]
            },
            "started_at": "2026-01-01T00:00:00Z",
            "completed_at": "2026-01-01T00:00:01Z",
            "duration_ms": 1000,
            "status": "success",
            "tasks": []
        })
        .to_string();

        let report: PipelineReport = serde_json::from_str(&legacy)?;
        assert_eq!(report.schema_version, "1");
        assert_eq!(report.project_name, None);
        assert_eq!(report.selection, None);
        assert_eq!(report.context.base_sha, None);
        assert!(report.context.metadata.is_empty());

        // Round-tripping preserves omission of optional empty fields
        let reserialized = serde_json::to_value(&report)?;
        assert_eq!(reserialized["schema_version"], "1");
        assert!(reserialized.get("project_name").is_none());
        assert!(reserialized.get("selection").is_none());
        assert!(reserialized["context"].get("base_sha").is_none());
        assert!(reserialized["context"].get("metadata").is_none());
        Ok(())
    }

    #[test]
    fn test_zero_work_report_serialization() -> TestResult {
        let mut report = create_test_report();
        report.selection = Some(ReportSelection::NoAffectedTasks);
        report.tasks.clear();
        report.context.base_sha = Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string());
        report
            .context
            .metadata
            .insert("run_id".to_string(), "123".to_string());

        let value = serde_json::to_value(&report)?;
        assert_eq!(value["schema_version"], "1");
        assert_eq!(value["selection"], "no_affected_tasks");
        assert_eq!(value["status"], "success");
        assert_eq!(value["tasks"], serde_json::json!([]));
        assert_eq!(
            value["context"]["base_sha"],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert_eq!(value["context"]["metadata"]["run_id"], "123");
        Ok(())
    }

    #[test]
    fn test_write_report_pretty_prints() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let report = create_test_report();

        write_report(&report, &report_path)?;

        let content = std::fs::read_to_string(&report_path)?;
        assert!(content.contains('\n'));
        assert!(content.contains("  "));
        Ok(())
    }

    #[test]
    fn test_write_report_includes_context() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let report = create_test_report();

        write_report(&report, &report_path)?;

        let file_content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&file_content)?;

        let ctx = &parsed["context"];
        assert_eq!(ctx["provider"], "github");
        assert_eq!(ctx["event"], "push");
        assert_eq!(ctx["ref_name"], "refs/heads/main");
        assert_eq!(ctx["sha"], "abc123");
        Ok(())
    }

    #[test]
    fn test_write_report_includes_tasks() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let report = create_test_report();

        write_report(&report, &report_path)?;

        let content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        let tasks = parsed["tasks"]
            .as_array()
            .ok_or("tasks should be an array")?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["name"], "build");
        assert_eq!(tasks[0]["status"], "success");
        assert_eq!(tasks[0]["duration_ms"], 500);
        Ok(())
    }

    #[test]
    fn test_write_report_failed_pipeline() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let mut report = create_test_report();
        report.status = PipelineStatus::Failed;
        report.tasks[0].status = TaskStatus::Failed;
        report.tasks[0].exit_code = Some(1);

        write_report(&report, &report_path)?;

        let content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_eq!(parsed["status"], "failed");
        assert_eq!(parsed["tasks"][0]["status"], "failed");
        assert_eq!(parsed["tasks"][0]["exit_code"], 1);
        Ok(())
    }

    #[test]
    fn test_write_report_cached_task() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let mut report = create_test_report();
        report.tasks[0].status = TaskStatus::Cached;

        write_report(&report, &report_path)?;

        let content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_eq!(parsed["tasks"][0]["status"], "cached");
        Ok(())
    }

    #[test]
    fn test_write_report_to_nested_directory() -> TestResult {
        let temp_dir = TempDir::new()?;
        let nested_path = temp_dir.path().join("nested").join("dir");
        std::fs::create_dir_all(&nested_path)?;
        let report_path = nested_path.join("report.json");
        let report = create_test_report();

        write_report(&report, &report_path)?;
        assert!(report_path.exists());
        Ok(())
    }

    #[test]
    fn test_write_report_invalid_path_fails() {
        let report = create_test_report();
        let invalid_path = Path::new("/nonexistent/dir/report.json");

        let result = write_report(&report, invalid_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_write_report_strict_file_atomic_and_cleans_up() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("strict-report.json");
        let report = create_test_report();

        write_report_strict_file(&report, &report_path)?;

        let parsed: PipelineReport = serde_json::from_str(&std::fs::read_to_string(&report_path)?)?;
        assert_eq!(parsed.project, "test-project");
        assert_eq!(parsed.selection, Some(ReportSelection::Executed));

        // No stray temp files remain in the directory
        let entries: Vec<_> =
            std::fs::read_dir(temp_dir.path())?.collect::<std::io::Result<_>>()?;
        assert_eq!(entries.len(), 1);
        Ok(())
    }

    #[test]
    fn test_write_report_strict_file_rejects_missing_parent_and_directory() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report = create_test_report();

        let missing_parent = temp_dir.path().join("does-not-exist").join("report.json");
        assert!(write_report_strict_file(&report, &missing_parent).is_err());

        assert!(write_report_strict_file(&report, temp_dir.path()).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_write_report_strict_file_refuses_symlink() -> TestResult {
        let temp_dir = TempDir::new()?;
        let target = temp_dir.path().join("real.json");
        std::fs::write(&target, "untouched")?;
        let link = temp_dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link)?;

        let report = create_test_report();
        let err = write_report_strict_file(&report, &link);
        assert!(err.is_err());
        assert_eq!(std::fs::read_to_string(&target)?, "untouched");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_strict_fd_hardens_and_writes_once_to_pipe() -> TestResult {
        use std::io::Read;
        use std::os::fd::IntoRawFd;

        let (mut reader, writer) = std::io::pipe()?;
        let raw_write_fd = writer.into_raw_fd();

        // Prepare hardens the FD with CLOEXEC and takes ownership.
        let owned = prepare_strict_fd(raw_write_fd)?;
        let flags = rustix::io::fcntl_getfd(&owned)?;
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));

        let report = create_test_report();
        write_report_strict_fd(&report, owned)?;

        let mut buf = String::new();
        reader.read_to_string(&mut buf)?;
        let parsed: PipelineReport = serde_json::from_str(&buf)?;
        assert_eq!(parsed.project, "test-project");
        assert_eq!(parsed.schema_version, "1");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_strict_fd_rejects_reserved_and_closed_fds() {
        assert!(harden_report_fd(-1).is_err());
        assert!(harden_report_fd(0).is_err());
        assert!(harden_report_fd(1).is_err());
        assert!(harden_report_fd(2).is_err());
        // Very high FD unlikely to be open
        assert!(harden_report_fd(987_654).is_err());
    }

    #[test]
    fn test_write_report_multiple_tasks() -> TestResult {
        let temp_dir = TempDir::new()?;
        let report_path = temp_dir.path().join("report.json");
        let mut report = create_test_report();
        report.tasks.push(TaskReport {
            name: "test".to_string(),
            status: TaskStatus::Success,
            duration_ms: 300,
            exit_code: Some(0),
            inputs_matched: vec!["tests/**/*.rs".to_string()],
            cache_key: None,
            outputs: vec![],
            captures: HashMap::new(),
        });
        report.tasks.push(TaskReport {
            name: "lint".to_string(),
            status: TaskStatus::Skipped,
            duration_ms: 0,
            exit_code: None,
            inputs_matched: vec![],
            cache_key: None,
            outputs: vec![],
            captures: HashMap::new(),
        });

        write_report(&report, &report_path)?;

        let content = std::fs::read_to_string(&report_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        let tasks = parsed["tasks"]
            .as_array()
            .ok_or("tasks should be an array")?;
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[1]["name"], "test");
        assert_eq!(tasks[2]["name"], "lint");
        assert_eq!(tasks[2]["status"], "skipped");
        Ok(())
    }
}
