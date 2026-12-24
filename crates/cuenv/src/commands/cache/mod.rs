//! Read-only cache diagnostics commands (`cuenv cache status | stats | verify`).

use crate::commands::task::{cache as task_cache, remote_cache};
use cuenv_core::{Error, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Output payload for `cuenv cache status`.
#[derive(Debug, Serialize)]
pub struct CacheStatusOutput {
    /// Resolved local cache directory.
    pub local_root: PathBuf,
    /// Whether the local cache root currently exists on disk.
    pub local_exists: bool,
    /// Remote cache configuration and live connectivity probe.
    pub remote: remote_cache::RemoteCacheStatus,
}

fn resolve_project_dir(path: &str) -> Result<PathBuf> {
    let raw = Path::new(path);
    if raw.is_absolute() {
        return Ok(raw.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(|e| Error::io("get current directory", e))?;
    Ok(cwd.join(raw))
}

fn load_project_cache_config(
    project_dir: &Path,
    package: &str,
) -> Option<cuenv_core::manifest::Cache> {
    let target_path = project_dir.canonicalize().ok()?;
    let module_root = crate::commands::env_file::find_cue_module_root(&target_path)?;
    let options = cuengine::ModuleEvalOptions {
        recursive: false,
        target_dir: Some(target_path.to_string_lossy().to_string()),
        ..Default::default()
    };
    let raw = cuengine::evaluate_module(&module_root, package, Some(&options)).ok()?;
    let rel_path = crate::commands::relative_path_from_root(&module_root, &target_path);
    let key = rel_path.to_string_lossy();
    let instance_json = raw
        .instances
        .get(key.as_ref())
        .or_else(|| raw.instances.get("."))?;
    let cache_value = instance_json.get("cache")?;
    serde_json::from_value(cache_value.clone()).ok()
}

/// Execute `cuenv cache status`.
///
/// # Errors
///
/// Returns an error if the working directory cannot be resolved or JSON output
/// cannot be serialized.
pub async fn execute_status(path: &str, package: &str, format: &str) -> Result<()> {
    let project_dir = resolve_project_dir(path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);
    let cache_config = load_project_cache_config(&project_dir, package);
    let remote = remote_cache::probe_status(cache_config.as_ref()).await;

    let output = CacheStatusOutput {
        local_exists: local_root.exists(),
        local_root,
        remote,
    };

    if format == "json" {
        let json = serde_json::to_string_pretty(&output)
            .map_err(|e| Error::configuration(format!("serialize cache status: {e}")))?;
        cuenv_events::println_redacted(&json);
        return Ok(());
    }

    let mut lines = vec![format!(
        "Local cache: {} ({})",
        output.local_root.display(),
        if output.local_exists {
            "present"
        } else {
            "not initialized"
        }
    )];
    if output.remote.configured {
        let endpoint = output.remote.endpoint.as_deref().unwrap_or("");
        let protocol = output.remote.protocol.as_deref().unwrap_or("grpc");
        lines.push(format!(
            "Remote cache: {endpoint} (protocol: {protocol}, state: {})",
            output.remote.state
        ));
        if let Some(instance) = &output.remote.instance
            && !instance.is_empty()
        {
            lines.push(format!("  instance: {instance}"));
        }
        lines.push(format!(
            "  upload: {}",
            if output.remote.upload_enabled {
                "enabled"
            } else if output.remote.upload_requested {
                "disabled (requested, awaiting strict confinement)"
            } else {
                "read-only"
            }
        ));
        if let Some(detail) = &output.remote.detail {
            lines.push(format!("  detail: {detail}"));
        }
    } else {
        lines.push("Remote cache: disabled (local-only)".to_string());
    }

    cuenv_events::println_redacted(&lines.join("\n"));
    Ok(())
}

/// The automatic cleanup as `cuenv cache stats` reports it.
#[derive(Debug, Serialize)]
struct BudgetReport {
    /// Size limit in bytes, when one is set.
    max_size_bytes: Option<u64>,
    /// Age limit in seconds, when one is set.
    max_age_seconds: Option<u64>,
    /// Where the limits come from.
    source: &'static str,
    /// When the last automatic pass ran, as seconds since the Unix epoch.
    last_pass_at: Option<u64>,
    /// How the last pass ended: `complete`, `scanning` or `deleting`.
    last_pass_outcome: Option<&'static str>,
    /// Bytes the last pass freed.
    last_pass_freed_bytes: Option<u64>,
    /// Limits that could not be read.
    problems: Vec<String>,
}

#[derive(Debug, Serialize)]
struct StatsOutput {
    #[serde(flatten)]
    stats: cuenv_cas::CacheStats,
    budget: BudgetReport,
}

fn budget_report(root: &Path) -> BudgetReport {
    use cuenv_task_exec::cache_budget::{BudgetInputs, CacheOwnership, LimitSource, resolve};

    // The project's own `cache.local` limits are not read here: they apply
    // only to a cache of the project's own, which the environment names.
    let resolved = resolve(
        &BudgetInputs::from_environment(None),
        CacheOwnership::from_environment(),
    );
    let last = cuenv_cas::budget::last_pass(root);
    let epoch_seconds = |at: std::time::SystemTime| {
        at.duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_secs())
            .ok()
    };
    BudgetReport {
        max_size_bytes: resolved.budget.max_bytes,
        max_age_seconds: resolved.budget.max_age.map(|age| age.as_secs()),
        source: if resolved.budget.is_unset() {
            "none"
        } else if resolved.max_size_source == Some(LimitSource::Project)
            || resolved.max_age_source == Some(LimitSource::Project)
        {
            "project"
        } else {
            "environment"
        },
        last_pass_at: last.and_then(|last| epoch_seconds(last.at)),
        last_pass_outcome: last.map(|last| match last.stopped {
            None => "complete",
            Some(cuenv_cas::GcStop::Scanning) => "scanning",
            Some(cuenv_cas::GcStop::Deleting) => "deleting",
        }),
        last_pass_freed_bytes: last.map(|last| last.bytes_freed),
        problems: resolved.problems,
    }
}

fn budget_lines(budget: &BudgetReport) -> Vec<String> {
    let limits = match (budget.max_size_bytes, budget.max_age_seconds) {
        (None, None) => "off (set CUENV_CACHE_MAX_SIZE and/or CUENV_CACHE_MAX_AGE)".to_owned(),
        (size, age) => [
            size.map(|bytes| format!("max size {}", format_bytes(bytes))),
            age.map(|seconds| format!("max age {}", format_age(seconds))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", "),
    };
    let last = match (budget.last_pass_at, budget.last_pass_outcome) {
        (Some(at), Some(outcome)) => {
            let ago = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at))
                .map_or(0, |since| since.as_secs());
            let freed = format_bytes(budget.last_pass_freed_bytes.unwrap_or(0));
            let how = match outcome {
                "scanning" => {
                    ", stopped: the cache is too large to read in the time limit; run `cuenv cache gc`"
                }
                "deleting" => ", stopped at its time limit and continues within the hour",
                _ => "",
            };
            format!("{} ago, freed {freed}{how}", format_age(ago))
        }
        _ => "none yet".to_owned(),
    };
    let mut lines = vec![
        format!("  Automatic cleanup: {limits}"),
        format!("  Last cleanup:      {last}"),
    ];
    lines.extend(
        budget
            .problems
            .iter()
            .map(|problem| format!("  Ignored limit:     {problem}")),
    );
    lines
}

/// A length of time as the largest whole unit: `45s`, `20m`, `3h`, `12d`.
fn format_age(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Execute `cuenv cache stats`.
///
/// # Errors
///
/// Returns an error if the cache root cannot be inspected.
pub fn execute_stats(path: &str, format: &str) -> Result<()> {
    let project_dir = resolve_project_dir(path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);
    let stats = cuenv_cas::maintenance::stats(&local_root)
        .map_err(|e| Error::configuration(format!("inspect cache stats: {e}")))?;
    let budget = budget_report(&local_root);

    if format == "json" {
        let json = serde_json::to_string_pretty(&StatsOutput { stats, budget })
            .map_err(|e| Error::configuration(format!("serialize cache stats: {e}")))?;
        cuenv_events::println_redacted(&json);
        return Ok(());
    }

    let mut lines = vec![
        format!("Cache root: {}", stats.root.display()),
        format!(
            "  CAS blobs:      {} ({})",
            stats.cas_blobs,
            format_bytes(stats.cas_bytes)
        ),
        format!(
            "  Action entries: {} ({})",
            stats.action_entries,
            format_bytes(stats.action_bytes)
        ),
        format!("  Temp staging:   {}", format_bytes(stats.temp_bytes)),
        format!("  Exec roots:     {}", format_bytes(stats.exec_bytes)),
        format!("  Other:          {}", format_bytes(stats.other_bytes)),
        format!("  Total:          {}", format_bytes(stats.total_bytes())),
    ];
    lines.extend(budget_lines(&budget));
    cuenv_events::println_redacted(&lines.join("\n"));
    Ok(())
}

/// Verification mode for `cuenv cache verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyMode {
    /// Inspect the store without modifying any files.
    ReadOnly,
    /// Delete corrupt CAS blobs and invalid/dangling ActionCache entries.
    Repair,
}

/// Arguments for `cuenv cache gc`.
#[derive(Debug, Clone)]
pub struct CacheGcArgs {
    /// Path to the CUE module or project directory.
    pub path: String,
    /// CUE package containing the cache configuration.
    pub package: String,
    /// Output format (`text` or `json`).
    pub format: String,
    /// Optional target maximum cache size string (e.g. `2G`, `500M`).
    pub max_size: Option<String>,
    /// Optional maximum entry age string (e.g. `7d`, `24h`).
    pub max_age: Option<String>,
    /// Preview deletions without removing files.
    pub dry_run: bool,
}

/// Arguments for `cuenv cache prune`.
#[derive(Debug, Clone)]
pub struct CachePruneArgs {
    /// Path to the CUE module or project directory.
    pub path: String,
    /// Output format (`text` or `json`).
    pub format: String,
    /// Preview deletions without removing files.
    pub dry_run: bool,
}

/// Execute `cuenv cache verify`.
///
/// # Errors
///
/// Returns an error if the store cannot be read or (in read-only mode) if any
/// corrupt blobs or invalid/dangling action entries are found.
pub async fn execute_verify(path: &str, format: &str, mode: VerifyMode) -> Result<()> {
    let project_dir = resolve_project_dir(path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);

    if mode == VerifyMode::Repair {
        let repair = cuenv_cas::maintenance::verify_and_repair(&local_root)
            .await
            .map_err(|e| Error::configuration(format!("repair local cache: {e}")))?;

        if format == "json" {
            let json = serde_json::to_string_pretty(&repair)
                .map_err(|e| Error::configuration(format!("serialize repair report: {e}")))?;
            cuenv_events::println_redacted(&json);
        } else {
            let text = format!(
                "Verified and repaired cache at {}: checked {} CAS blob(s), {} action entry(ies); removed {} corrupt blob(s), {} invalid action entry(ies)",
                repair.verify.root.display(),
                repair.verify.cas_blobs_checked,
                repair.verify.action_entries_checked,
                repair.blobs_removed,
                repair.actions_removed,
            );
            cuenv_events::println_redacted(&text);
        }
        return Ok(());
    }

    let report = cuenv_cas::maintenance::verify(&local_root)
        .await
        .map_err(|e| Error::configuration(format!("verify local cache: {e}")))?;

    if format == "json" {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| Error::configuration(format!("serialize verify report: {e}")))?;
        cuenv_events::println_redacted(&json);
    } else {
        let mut lines = vec![format!(
            "Verified cache at {}: {} CAS blob(s), {} action entry(ies)",
            report.root.display(),
            report.cas_blobs_checked,
            report.action_entries_checked
        )];
        if report.is_ok() {
            lines.push("Status: OK".to_string());
        } else {
            lines.push(format!(
                "Status: FAILED ({} corrupt blob(s), {} invalid action entry(ies))",
                report.corrupt_blobs.len(),
                report.invalid_actions.len()
            ));
            for blob in &report.corrupt_blobs {
                lines.push(format!(
                    "  corrupt blob {}: {}",
                    blob.expected_hash, blob.reason
                ));
            }
            for action in &report.invalid_actions {
                lines.push(format!(
                    "  invalid action {}: {}",
                    action.action_hash, action.reason
                ));
            }
        }
        cuenv_events::println_redacted(&lines.join("\n"));
    }

    if !report.is_ok() {
        return Err(Error::configuration(format!(
            "cache verification failed: {} corrupt blob(s), {} invalid action entry(ies)",
            report.corrupt_blobs.len(),
            report.invalid_actions.len()
        )));
    }
    Ok(())
}

/// Execute `cuenv cache gc`.
///
/// # Errors
///
/// Returns an error if size/duration flags are invalid or GC fails.
pub async fn execute_gc(args: CacheGcArgs) -> Result<()> {
    let project_dir = resolve_project_dir(&args.path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);
    // A flag wins; without one, the project's own limits are the default.
    let project_limits = (args.max_size.is_none() || args.max_age.is_none())
        .then(|| load_project_cache_config(&project_dir, &args.package)?.local)
        .flatten();
    let max_size = args
        .max_size
        .or_else(|| project_limits.as_ref()?.max_size.clone());
    let max_age = args
        .max_age
        .or_else(|| project_limits.as_ref()?.max_age.clone());
    let max_bytes = max_size
        .as_deref()
        .map(cuenv_cas::budget::parse_byte_size)
        .transpose()
        .map_err(|e| Error::configuration(e.to_string()))?;
    let max_age = max_age
        .as_deref()
        .map(cuenv_cas::budget::parse_duration)
        .transpose()
        .map_err(|e| Error::configuration(e.to_string()))?;

    // A person asked for this pass, so it runs to completion; the automatic
    // pass is the one with a time limit.
    let report = cuenv_cas::maintenance::gc(
        &local_root,
        cuenv_cas::GcOptions {
            max_bytes,
            max_age,
            grace_window: cuenv_cas::DEFAULT_GC_GRACE_WINDOW,
            dry_run: args.dry_run,
            time_limit: None,
        },
    )
    .await
    .map_err(|e| Error::configuration(format!("garbage-collect local cache: {e}")))?;

    render_gc_report(&report, &args.format)
}

/// Execute `cuenv cache prune`.
///
/// # Errors
///
/// Returns an error if the local cache cannot be pruned.
pub async fn execute_prune(args: CachePruneArgs) -> Result<()> {
    let project_dir = resolve_project_dir(&args.path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);

    let report = cuenv_cas::maintenance::prune(
        &local_root,
        cuenv_cas::PruneOptions {
            grace_window: cuenv_cas::DEFAULT_GC_GRACE_WINDOW,
            dry_run: args.dry_run,
        },
    )
    .await
    .map_err(|e| Error::configuration(format!("prune local cache: {e}")))?;

    render_gc_report(&report, &args.format)
}

fn render_gc_report(report: &cuenv_cas::GcReport, format: &str) -> Result<()> {
    if format == "json" {
        let json = serde_json::to_string_pretty(report)
            .map_err(|e| Error::configuration(format!("serialize gc report: {e}")))?;
        cuenv_events::println_redacted(&json);
        return Ok(());
    }

    let prefix = if report.dry_run { "[dry-run] " } else { "" };
    let text = format!(
        "{prefix}Cache cleanup at {}:\n  Action entries removed: {} ({})\n  CAS blobs removed:      {} ({})\n  Temp entries removed:   {} ({})\n  Total freed:            {}\n  Protected (grace):      {} blob(s), {} action entry(ies)",
        report.root.display(),
        report.actions_removed,
        format_bytes(report.actions_bytes_freed),
        report.blobs_removed,
        format_bytes(report.blobs_bytes_freed),
        report.temp_entries_removed,
        format_bytes(report.temp_bytes_freed),
        format_bytes(report.total_bytes_freed()),
        report.protected_recent_blobs,
        report.protected_recent_actions,
    );
    cuenv_events::println_redacted(&text);
    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{}.{:02} GiB", bytes / GIB, (bytes % GIB) * 100 / GIB)
    } else if bytes >= MIB {
        format!("{}.{:02} MiB", bytes / MIB, (bytes % MIB) * 100 / MIB)
    } else if bytes >= KIB {
        format!("{}.{:02} KiB", bytes / KIB, (bytes % KIB) * 100 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Arguments for `cuenv cache diff`.
#[derive(Debug, Clone)]
pub struct CacheDiffArgs {
    /// Baseline action digest (`<sha256>` or `<sha256>/<size>`).
    pub left: String,
    /// Target action digest (`<sha256>` or `<sha256>/<size>`).
    pub right: String,
    /// Path to the CUE module or project directory.
    pub path: String,
    /// Output format (`text` or `json`).
    pub format: String,
}

/// Execute `cuenv cache inspect <digest>`.
///
/// # Errors
///
/// Returns an error if the action cannot be resolved or decoded from the local CAS.
pub async fn execute_inspect(digest: &str, path: &str, format: &str) -> Result<()> {
    let project_dir = resolve_project_dir(path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);
    let info = cuenv_cas::inspect_action(&local_root, digest)
        .await
        .map_err(|e| Error::configuration(format!("inspect action '{digest}': {e}")))?;

    if format == "json" {
        let json = serde_json::to_string_pretty(&info)
            .map_err(|e| Error::configuration(format!("serialize action inspection: {e}")))?;
        cuenv_events::println_redacted(&json);
        return Ok(());
    }

    let mut lines = vec![
        format!("Action:            {}", info.action_digest),
        format!("Semantics version: v{}", info.action_semantics_version),
        format!("Working directory: {}", info.working_directory),
        format!("Command:           {}", info.arguments.join(" ")),
        format!(
            "Input root:        {} ({} files)",
            info.input_root_digest,
            info.inputs.len()
        ),
    ];
    if !info.platform.is_empty() {
        lines.push("Platform:".to_string());
        for (k, v) in &info.platform {
            lines.push(format!("  {k} = {v}"));
        }
    }
    if !info.environment_variables.is_empty() {
        lines.push("Environment:".to_string());
        for (k, v) in &info.environment_variables {
            lines.push(format!("  {k}={v}"));
        }
    }
    if !info.output_paths.is_empty() {
        lines.push(format!(
            "Declared outputs:  {}",
            info.output_paths.join(", ")
        ));
    }
    if let Some(result) = &info.cached_result {
        lines.push(format!(
            "Cached result:     exit {} ({} files, {} dirs)",
            result.exit_code,
            result.output_files.len(),
            result.output_directories.len()
        ));
    } else {
        lines.push("Cached result:     none in local action cache".to_string());
    }
    cuenv_events::println_redacted(&lines.join("\n"));
    Ok(())
}

/// Execute `cuenv cache diff <left> <right>`.
///
/// # Errors
///
/// Returns an error if either action cannot be resolved or decoded from the local CAS.
pub async fn execute_diff(args: CacheDiffArgs) -> Result<()> {
    let project_dir = resolve_project_dir(&args.path)?;
    let local_root = task_cache::resolve_cache_root(&project_dir);
    let diff = cuenv_cas::diff_actions(&local_root, &args.left, &args.right)
        .await
        .map_err(|e| Error::configuration(format!("diff actions: {e}")))?;

    if args.format == "json" {
        let json = serde_json::to_string_pretty(&diff)
            .map_err(|e| Error::configuration(format!("serialize action diff: {e}")))?;
        cuenv_events::println_redacted(&json);
        return Ok(());
    }

    if diff.identical {
        cuenv_events::println_redacted(&format!(
            "Actions {} and {} have identical keys.",
            diff.left, diff.right
        ));
        return Ok(());
    }

    let mut lines = vec![format!("Diff {} -> {}", diff.left, diff.right)];
    if let Some(sem) = &diff.action_semantics_version {
        lines.push(format!("  semantics: v{} -> v{}", sem.left, sem.right));
    }
    if let Some(wd) = &diff.working_directory {
        lines.push(format!("  workdir:   {} -> {}", wd.left, wd.right));
    }
    if let Some(argv) = &diff.arguments {
        lines.push(format!("  - argv: {}", argv.left.join(" ")));
        lines.push(format!("  + argv: {}", argv.right.join(" ")));
    }
    append_map_diff(&mut lines, "platform", &diff.platform);
    append_map_diff(&mut lines, "env", &diff.environment);
    if !diff.outputs.is_empty() {
        lines.push("  outputs:".to_string());
        for path in &diff.outputs.removed {
            lines.push(format!("    - {path}"));
        }
        for path in &diff.outputs.added {
            lines.push(format!("    + {path}"));
        }
    }
    if !diff.inputs.is_empty() {
        lines.push("  inputs:".to_string());
        for path in &diff.inputs.removed {
            lines.push(format!("    - {path}"));
        }
        for path in &diff.inputs.added {
            lines.push(format!("    + {path}"));
        }
        for (path, change) in &diff.inputs.changed {
            lines.push(format!(
                "    ~ {path} ({} -> {})",
                change.left.digest.hash, change.right.digest.hash
            ));
        }
    }
    append_map_diff(&mut lines, "symlinks", &diff.symlinks);
    if let Some(root) = &diff.input_root {
        lines.push(format!(
            "  input root: {} -> {}",
            root.left.hash, root.right.hash
        ));
    }
    cuenv_events::println_redacted(&lines.join("\n"));
    Ok(())
}

fn append_map_diff(lines: &mut Vec<String>, label: &str, diff: &cuenv_cas::MapDiff) {
    if diff.is_empty() {
        return;
    }
    lines.push(format!("  {label}:"));
    for (k, v) in &diff.removed {
        lines.push(format!("    - {k}={v}"));
    }
    for (k, v) in &diff.added {
        lines.push(format!("    + {k}={v}"));
    }
    for (k, change) in &diff.changed {
        lines.push(format!("    ~ {k}: {} -> {}", change.left, change.right));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> BudgetReport {
        BudgetReport {
            max_size_bytes: None,
            max_age_seconds: None,
            source: "none",
            last_pass_at: None,
            last_pass_outcome: None,
            last_pass_freed_bytes: None,
            problems: Vec::new(),
        }
    }

    #[test]
    fn ages_read_as_the_largest_whole_unit() {
        assert_eq!(format_age(45), "45s");
        assert_eq!(format_age(20 * 60), "20m");
        assert_eq!(format_age(3 * 3600 + 59), "3h");
        assert_eq!(format_age(12 * 86_400), "12d");
    }

    #[test]
    fn stats_say_cleanup_is_off_until_a_limit_is_set() {
        let lines = budget_lines(&report());
        assert!(lines[0].contains("off"), "{lines:?}");
        assert!(lines[0].contains("CUENV_CACHE_MAX_SIZE"), "{lines:?}");
        assert!(lines[1].contains("none yet"), "{lines:?}");
    }

    #[test]
    fn stats_show_the_limits_and_how_the_last_pass_ended() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let lines = budget_lines(&BudgetReport {
            max_size_bytes: Some(20 * 1024 * 1024 * 1024),
            max_age_seconds: Some(30 * 86_400),
            source: "environment",
            last_pass_at: Some(now - 2 * 3600),
            last_pass_outcome: Some("deleting"),
            last_pass_freed_bytes: Some(1024 * 1024),
            problems: vec!["invalid byte size 'lots' (from the environment)".to_owned()],
        });
        assert!(
            lines[0].contains("max size 20.00 GiB, max age 30d"),
            "{lines:?}"
        );
        assert!(lines[1].contains("2h ago, freed 1.00 MiB"), "{lines:?}");
        assert!(lines[1].contains("continues within the hour"), "{lines:?}");
        assert!(lines[2].contains("invalid byte size 'lots'"), "{lines:?}");
    }
}
