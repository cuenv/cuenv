//! A timing harness for the lock and state-write path against a remote-like
//! bucket. Run it on demand:
//!
//! ```text
//! cargo test -p cuenv-infrastructure --lib state::object::bench -- --ignored --nocapture
//! ```
//!
//! The fake server answers after a fixed round-trip delay, and the client
//! keeps the write pacing Cloudflare R2 needs (one write per second to a
//! key), so the numbers show what the protocol costs on R2 without needing a
//! bucket. They are a model: real latency varies, but request counts and
//! enforced waits are exact.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::{Duration, Instant};

use serde_json::json;

use super::fake::FakeS3;
use super::{AddressingChoice, Credentials, ObjectStateStore, ObjectStoreConfiguration};
use crate::state::{LockRequest, ManagedResource, ResourceAddress, StateLock, StateStore};
use crate::tenant::{ProjectInstance, TenantKey};

/// Round trip to the bucket. A laptop to R2 is typically 40 to 120 ms; CI
/// runners in the same region are closer to 20 ms.
const ROUND_TRIP: Duration = Duration::from_millis(60);

/// Resources recorded during the simulated apply.
const RESOURCES: usize = 10;

fn tenant() -> TenantKey {
    TenantKey::try_new("example.com/infra", "web").unwrap()
}

/// Write one line of the report to standard output.
fn report(line: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    // A report that cannot be written has nowhere else to go.
    let _ = writeln!(out, "{line}");
}

fn store(server: &FakeS3, write_interval: Duration) -> ObjectStateStore {
    ObjectStateStore::try_new(ObjectStoreConfiguration {
        endpoint: Some(server.endpoint.clone()),
        bucket: "state".into(),
        region: "auto".into(),
        root: None,
        addressing: AddressingChoice::Path,
        credentials: Credentials {
            access_key_id: "access-key-id-value".into(),
            secret_access_key: "secret-access-key-value".into(),
            session_token: None,
        },
        package: "cuenv".into(),
        history: 3,
        minimum_write_interval: Some(write_interval),
        probe_tenant: Some(tenant()),
    })
    .unwrap()
}

fn record(index: usize) -> ManagedResource {
    ManagedResource {
        address: ResourceAddress::new("cloudflare_record", format!("record-{index}")),
        provider: "cloudflare".into(),
        provider_source: "registry.terraform.io/cloudflare/cloudflare".into(),
        schema_version: 0,
        state: json!({"id": format!("id-{index}")}),
        private: Vec::new(),
        dependencies: Vec::new(),
        sensitive_attributes: Vec::new(),
        tainted: false,
        identity: None,
        serial: 0,
        generation: uuid::Uuid::nil(),
    }
}

fn requests_by_method(server: &FakeS3, skip: usize) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for request in server.requests().into_iter().skip(skip) {
        *counts.entry(request.method).or_default() += 1;
    }
    counts
}

fn summary(server: &FakeS3, skip: usize) -> String {
    requests_by_method(server, skip)
        .iter()
        .map(|(method, count)| format!("{method} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One simulated apply of [`RESOURCES`] resources: the capability probe, the
/// lock, one state write per resource, and the release.
async fn apply(write_interval: Duration) -> Vec<(&'static str, Duration, String)> {
    let server = FakeS3::start().await.unwrap();
    let instance = ProjectInstance::try_new("services/web", "cuenv").unwrap();
    // An earlier run created the project's state, as in every run but the
    // first. A separate store keeps its write pacing out of the measurement.
    let earlier = store(&server, Duration::ZERO);
    earlier.migrate().await.unwrap();
    let first = StateLock::generate();
    earlier
        .acquire_lock(
            &tenant(),
            &LockRequest {
                lock: &first,
                holder: "setup",
                instance: Some(&instance),
            },
        )
        .await
        .unwrap();
    earlier.unlock(&tenant(), &first).await.unwrap();
    let setup_requests = server.requests().len();
    server.set_latency(ROUND_TRIP);
    let store = store(&server, write_interval);
    let mut stages = Vec::new();
    let mut previous = setup_requests;
    let mut mark = |name: &'static str, started: Instant, server: &FakeS3| {
        let seen = server.requests().len();
        stages.push((
            name,
            started.elapsed(),
            format!("{} requests", seen - previous),
        ));
        previous = seen;
    };

    let started = Instant::now();
    store.migrate().await.unwrap();
    mark("capability probe", started, &server);

    let lock = StateLock::generate();
    let started = Instant::now();
    store
        .acquire_lock(
            &tenant(),
            &LockRequest {
                lock: &lock,
                holder: "bench",
                instance: Some(&instance),
            },
        )
        .await
        .unwrap();
    mark("acquire lock", started, &server);

    let started = Instant::now();
    for index in 0..RESOURCES {
        store.put(&tenant(), &lock, &record(index)).await.unwrap();
    }
    mark("record resources", started, &server);

    let started = Instant::now();
    store.unlock(&tenant(), &lock).await.unwrap();
    mark("release lock", started, &server);
    stages.push((
        "all requests",
        Duration::ZERO,
        summary(&server, setup_requests),
    ));
    if std::env::var_os("BENCH_REQUESTS").is_some() {
        for request in server.requests().into_iter().skip(setup_requests) {
            report(format_args!("    {} {}", request.method, request.key));
        }
    }
    stages
}

fn print(title: &str, stages: &[(&'static str, Duration, String)]) {
    let total: Duration = stages.iter().map(|(_, time, _)| *time).sum();
    report(format_args!("\n{title}"));
    for (name, time, note) in stages {
        report(format_args!("  {name:<18} {:>8.2?}  {note}", time));
    }
    report(format_args!("  {:<18} {:>8.2?}", "total", total));
}

#[tokio::test]
#[ignore = "timing harness; run with --ignored --nocapture"]
async fn bench_state_path() {
    print(
        &format!(
            "R2 profile: {} ms round trip, writes paced 1 s apart, {RESOURCES} resources",
            ROUND_TRIP.as_millis()
        ),
        &apply(Duration::from_secs(1)).await,
    );
    print(
        &format!(
            "Plain S3 profile: {} ms round trip, no write pacing, {RESOURCES} resources",
            ROUND_TRIP.as_millis()
        ),
        &apply(Duration::ZERO).await,
    );
}
