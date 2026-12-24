//! A backend that fails fails the release and stops the backends after it.

use super::{OrchestratorConfig, ReleaseOrchestrator, ReleasePhase};
use crate::artifact::{PackagedArtifact, Target};
use crate::backends::{BackendContext, PublishResult, ReleaseBackend};
use crate::error::{Error, Result};
use crate::portable::tests::elf;
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum Outcome {
    Publishes,
    ReportsFailure,
    ReturnsError,
}

/// A backend that does nothing but count its calls and answer as told.
struct Fake {
    name: &'static str,
    outcome: Outcome,
    calls: Arc<AtomicUsize>,
}

impl Fake {
    fn boxed(name: &'static str, outcome: Outcome) -> (Box<dyn ReleaseBackend>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let backend = Self {
            name,
            outcome,
            calls: Arc::clone(&calls),
        };
        (Box::new(backend), calls)
    }
}

impl ReleaseBackend for Fake {
    fn name(&self) -> &'static str {
        self.name
    }

    fn publish<'a>(
        &'a self,
        _ctx: &'a BackendContext,
        _artifacts: &'a [PackagedArtifact],
    ) -> Pin<Box<dyn Future<Output = Result<PublishResult>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let outcome = self.outcome;
        let name = self.name;
        Box::pin(async move {
            match outcome {
                Outcome::Publishes => Ok(PublishResult::success(name, "published")),
                Outcome::ReportsFailure => Ok(PublishResult::failure(name, "upload refused")),
                Outcome::ReturnsError => Err(Error::publish(format!("{name} is down"), None)),
            }
        })
    }
}

/// Publishes one prebuilt binary through `backends`, in order.
async fn publish(backends: Vec<Box<dyn ReleaseBackend>>) -> super::ReleaseReport {
    let dist = TempDir::new().expect("tempdir");
    let folder = dist.path().join(Target::LinuxX64.short_id());
    fs::create_dir_all(&folder).expect("create target directory");
    fs::write(folder.join("cuenv"), elf(None, &[], None)).expect("write binary");
    let config = OrchestratorConfig::new("cuenv", "1.2.3")
        .with_targets(vec![Target::LinuxX64])
        .with_output_dir(dist.path().join("out"))
        .with_prebuilt_dir(dist.path());
    ReleaseOrchestrator::new(config)
        .with_backends(backends)
        .run(ReleasePhase::Publish)
        .await
        .expect("the orchestrator reports a failed backend, it does not raise it")
}

#[tokio::test]
async fn backends_that_all_publish_make_a_successful_release() {
    let (github, github_calls) = Fake::boxed("github", Outcome::Publishes);
    let (homebrew, homebrew_calls) = Fake::boxed("homebrew", Outcome::Publishes);

    let report = publish(vec![github, homebrew]).await;

    assert!(report.success);
    assert_eq!(github_calls.load(Ordering::SeqCst), 1);
    assert_eq!(homebrew_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_backend_that_reports_failure_fails_the_release_and_stops_the_next_one() {
    let (github, github_calls) = Fake::boxed("github", Outcome::ReportsFailure);
    let (homebrew, homebrew_calls) = Fake::boxed("homebrew", Outcome::Publishes);

    let report = publish(vec![github, homebrew]).await;

    assert!(!report.success);
    assert_eq!(github_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        homebrew_calls.load(Ordering::SeqCst),
        0,
        "the formula would point at assets that were never uploaded"
    );
    let skipped = &report.backend_results[1];
    assert_eq!(skipped.backend, "homebrew");
    assert!(!skipped.success);
    assert!(skipped.message.contains("github"), "{}", skipped.message);
}

#[tokio::test]
async fn a_backend_that_errors_fails_the_release_and_stops_the_next_one() {
    let (github, _) = Fake::boxed("github", Outcome::ReturnsError);
    let (homebrew, homebrew_calls) = Fake::boxed("homebrew", Outcome::Publishes);

    let report = publish(vec![github, homebrew]).await;

    assert!(!report.success);
    assert_eq!(homebrew_calls.load(Ordering::SeqCst), 0);
    assert!(report.backend_results[0].message.contains("github is down"));
}
