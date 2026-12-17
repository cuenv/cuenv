//! CI report writing, provider notification, and CI-context helpers.

use crate::ir::CachePolicy;
use crate::provider::CIProvider;
use crate::report::PipelineReport;

use cuenv_core::Result;
use cuenv_core::ci::AnnotationValue;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where `cuenv ci` writes its JSON pipeline report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReportSink {
    /// Best-effort local `.cuenv/reports/<sha>/<project>.json` and job summary.
    #[default]
    Default,
    /// Strict atomic JSON report at a single file path (refuses symlinks, syncs, renames).
    StrictFile(PathBuf),
    /// Strict write-once JSON report to an inherited Unix file descriptor.
    #[cfg(unix)]
    StrictFd(i32),
}

/// Parameters for writing a completed pipeline report to a prepared sink.
#[derive(Clone, Copy)]
pub(super) struct ReportWriteRequest<'a> {
    pub(super) report: &'a PipelineReport,
    pub(super) context: &'a crate::context::CIContext,
    pub(super) project_path: &'a Path,
}

/// Prepared report sink ready for execution and write-once completion.
pub(super) enum PreparedReportSink {
    Default,
    StrictFile(PathBuf),
    #[cfg(unix)]
    StrictFd(Option<std::os::fd::OwnedFd>),
}

impl PreparedReportSink {
    /// Prepare the report sink before CUE evaluation, hooks, or task execution.
    ///
    /// For `ReportSink::StrictFd`, this immediately validates the descriptor,
    /// sets `FD_CLOEXEC`, and (on Linux) sets `PR_SET_DUMPABLE=0`.
    pub(super) fn prepare(sink: ReportSink) -> Result<Self> {
        match sink {
            ReportSink::Default => Ok(Self::Default),
            ReportSink::StrictFile(path) => Ok(Self::StrictFile(path)),
            #[cfg(unix)]
            ReportSink::StrictFd(fd) => {
                let owned = crate::report::json::prepare_strict_fd(fd)?;
                Ok(Self::StrictFd(Some(owned)))
            }
        }
    }

    /// Whether this sink requires single-project strict reporting semantics.
    pub(super) const fn is_strict(&self) -> bool {
        match self {
            Self::Default => false,
            Self::StrictFile(_) => true,
            #[cfg(unix)]
            Self::StrictFd(_) => true,
        }
    }

    /// Write the pipeline report according to the sink's durability semantics.
    pub(super) fn write_report(&mut self, request: ReportWriteRequest<'_>) -> Result<()> {
        match self {
            Self::Default => {
                write_default_pipeline_report(request);
                Ok(())
            }
            Self::StrictFile(path) => {
                crate::report::json::write_report_strict_file(request.report, path)?;
                cuenv_events::emit_ci_report!(path.display());
                Ok(())
            }
            #[cfg(unix)]
            Self::StrictFd(slot) => {
                let fd = slot.take().ok_or_else(|| {
                    cuenv_core::Error::execution(
                        "Strict report file descriptor was already written",
                    )
                })?;
                crate::report::json::write_report_strict_fd(request.report, fd)
            }
        }
    }
}

pub(super) fn cache_policy_override_for(
    context: &crate::context::CIContext,
) -> Option<CachePolicy> {
    if is_fork_pr(context) {
        Some(CachePolicy::Readonly)
    } else {
        None
    }
}

/// Write pipeline report to default local disk path (best-effort) and job summary.
fn write_default_pipeline_report(request: ReportWriteRequest<'_>) {
    let report_dir = Path::new(".cuenv/reports");
    if let Err(e) = std::fs::create_dir_all(report_dir) {
        tracing::warn!(error = %e, "Failed to create report directory");
        return;
    }

    let sha_dir = report_dir.join(&request.context.sha);
    let _ = std::fs::create_dir_all(&sha_dir);

    let project_filename = request
        .project_path
        .display()
        .to_string()
        .replace(['/', '\\'], "-")
        + ".json";
    let report_path = sha_dir.join(project_filename);

    if let Err(e) = crate::report::json::write_report(request.report, &report_path) {
        tracing::warn!(error = %e, "Failed to write report");
    } else {
        cuenv_events::emit_ci_report!(report_path.display());
    }

    if let Err(e) = crate::report::markdown::write_job_summary(request.report) {
        tracing::warn!(error = %e, "Failed to write job summary");
    }
}

/// Notify CI provider about pipeline results.
pub(super) async fn notify_provider(
    provider: &dyn CIProvider,
    report: &PipelineReport,
    pipeline_name: &str,
) {
    let check_name = format!("cuenv: {pipeline_name}");
    match provider.create_check(&check_name).await {
        Ok(handle) => {
            if let Err(e) = provider.complete_check(&handle, report).await {
                tracing::warn!(error = %e, "Failed to complete check run");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "Failed to create check run");
        }
    }

    if let Err(e) = provider.upload_report(report).await {
        tracing::warn!(error = %e, "Failed to post PR comment");
    }
}

/// Resolve pipeline annotation values from capture refs and literals.
pub(super) fn resolve_annotations(
    annotations: &HashMap<String, AnnotationValue>,
    all_captures: &HashMap<String, HashMap<String, String>>,
) -> HashMap<String, String> {
    annotations
        .iter()
        .filter_map(|(label, value)| {
            let resolved = match value {
                AnnotationValue::Literal(s) => Some(s.clone()),
                AnnotationValue::CaptureRef {
                    cuenv_capture_ref,
                    cuenv_task,
                    cuenv_capture,
                } => {
                    if !cuenv_capture_ref {
                        tracing::warn!(label, "Annotation has cuenvCaptureRef=false, skipping");
                        return None;
                    }
                    all_captures
                        .get(cuenv_task.as_str())
                        .and_then(|caps| caps.get(cuenv_capture.as_str()))
                        .cloned()
                }
            };
            resolved.map(|v| (label.clone(), v))
        })
        .collect()
}

/// Register common CI secret environment variables for redaction.
pub(super) fn register_ci_secrets() {
    const SECRET_PATTERNS: &[&str] = &[
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "ACTIONS_RUNTIME_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AZURE_CLIENT_SECRET",
        "GCP_SERVICE_ACCOUNT_KEY",
        "CACHIX_AUTH_TOKEN",
        "CODECOV_TOKEN",
        "CUE_REGISTRY_TOKEN",
        "VSCE_PAT",
        "NPM_TOKEN",
        "CARGO_REGISTRY_TOKEN",
        "PYPI_TOKEN",
        "DOCKER_PASSWORD",
        "CLOUDFLARE_API_TOKEN",
        "OP_SERVICE_ACCOUNT_TOKEN",
        "CUENV_SECRET_SALT",
        "CUENV_SECRET_SALT_PREV",
    ];

    for pattern in SECRET_PATTERNS {
        if let Ok(value) = std::env::var(pattern) {
            cuenv_events::register_secret(value);
        }
    }
}

/// Check if this is a fork PR, which should use a readonly cache.
fn is_fork_pr(context: &crate::context::CIContext) -> bool {
    context.event == "pull_request" && context.ref_name.starts_with("refs/pull/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::CIContext;
    use crate::report::{ContextReport, PipelineStatus, REPORT_SCHEMA_VERSION, ReportSelection};
    use chrono::Utc;
    use std::collections::BTreeMap;
    use std::error::Error;
    use tempfile::TempDir;

    type TestResult<T = ()> = std::result::Result<T, Box<dyn Error>>;

    fn sample_report() -> PipelineReport {
        PipelineReport {
            schema_version: REPORT_SCHEMA_VERSION.to_string(),
            version: "0.88.1".to_string(),
            project: ".".to_string(),
            project_name: Some("fixture".to_string()),
            pipeline: "default".to_string(),
            selection: Some(ReportSelection::NoAffectedTasks),
            context: ContextReport {
                provider: "external".to_string(),
                event: "push".to_string(),
                ref_name: "refs/heads/main".to_string(),
                base_ref: None,
                base_sha: None,
                sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                changed_files: vec![],
                no_base: None,
                metadata: BTreeMap::new(),
            },
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: Some(0),
            status: PipelineStatus::Success,
            tasks: vec![],
            annotations: HashMap::new(),
        }
    }

    #[test]
    fn strict_file_sink_writes_atomically_and_propagates_errors() -> TestResult {
        let dir = TempDir::new()?;
        let out = dir.path().join("out.json");
        let report = sample_report();
        let context = CIContext::default();

        let mut sink = PreparedReportSink::prepare(ReportSink::StrictFile(out.clone()))?;
        assert!(sink.is_strict());
        sink.write_report(ReportWriteRequest {
            report: &report,
            context: &context,
            project_path: Path::new("."),
        })?;
        assert!(out.exists());

        // Missing parent directory fails strictly
        let bad = dir.path().join("missing").join("out.json");
        let mut bad_sink = PreparedReportSink::prepare(ReportSink::StrictFile(bad))?;
        let err = bad_sink.write_report(ReportWriteRequest {
            report: &report,
            context: &context,
            project_path: Path::new("."),
        });
        assert!(err.is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn strict_fd_sink_writes_once_and_rejects_second_write() -> TestResult {
        use std::io::Read;
        use std::os::fd::IntoRawFd;

        let (mut reader, writer) = std::io::pipe()?;
        let raw_fd = writer.into_raw_fd();
        let report = sample_report();
        let context = CIContext::default();

        let mut sink = PreparedReportSink::prepare(ReportSink::StrictFd(raw_fd))?;
        assert!(sink.is_strict());
        sink.write_report(ReportWriteRequest {
            report: &report,
            context: &context,
            project_path: Path::new("."),
        })?;

        // Second write must fail
        let second = sink.write_report(ReportWriteRequest {
            report: &report,
            context: &context,
            project_path: Path::new("."),
        });
        assert!(second.is_err());

        let mut payload = String::new();
        reader.read_to_string(&mut payload)?;
        let parsed: PipelineReport = serde_json::from_str(&payload)?;
        assert_eq!(parsed.selection, Some(ReportSelection::NoAffectedTasks));
        Ok(())
    }
}
