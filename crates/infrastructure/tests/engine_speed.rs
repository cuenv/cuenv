//! How long a plan and an apply take against a remote-like state store and a
//! provider with a remote API's latency. A timing harness, not a test of
//! behaviour: it is ignored unless asked for.
//!
//! ```text
//! (cd crates/infrastructure/tests/fake_provider && go build -o /tmp/terraform-provider-fake .)
//! CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER=/tmp/terraform-provider-fake \
//!   cargo test -p cuenv-infrastructure --features fake-s3 --test engine_speed \
//!   -- --ignored --nocapture
//! ```
//!
//! The state store is the object store over the in-process fake S3 server,
//! answering after `SPEED_S3_LATENCY_MS` (default 60) and pacing writes one
//! second apart as Cloudflare R2 requires. The provider answers every read,
//! plan and apply after `SPEED_PROVIDER_LATENCY_MS` (default 150).
//! `SPEED_RESOURCES` (default 20) independent resources are declared.

#![cfg(feature = "fake-s3")]
// A report to read on a terminal is this harness's output, and its setup
// has no caller to return an error to.
#![allow(clippy::print_stdout, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cuenv_infrastructure::fake::FakeS3;
use cuenv_infrastructure::{
    AddressingChoice, ApplyContext, Cancellation, Credentials, EngineOptions, EngineSetup,
    InfrastructureEngine, ObjectStateStore, ObjectStoreConfiguration, PlanMode, ProjectInstance,
    StateStore, TenantKey,
};
use cuenv_manifest::manifest::Infrastructure;
use serde_json::json;

type TestResult<Success = ()> = Result<Success, Box<dyn std::error::Error>>;

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn tenant() -> TenantKey {
    TenantKey::try_new("example.com/speed", "web").unwrap()
}

fn store(server: &FakeS3) -> ObjectStateStore {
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
        // What R2 needs; the object store applies it on R2 hosts by itself.
        minimum_write_interval: Some(Duration::from_secs(1)),
        probe_tenant: Some(tenant()),
    })
    .unwrap()
}

fn infrastructure(provider: &str, directory: &std::path::Path, resources: usize) -> Infrastructure {
    let mut declared = serde_json::Map::new();
    for index in 0..resources {
        declared.insert(
            format!("object-{index}"),
            json!({"type": "fake_obj", "configuration": {"key": format!("key-{index}")}}),
        );
    }
    serde_json::from_value(json!({
        "state": {"turso": {"url": "http://unused"}},
        "providers": {"fake": {
            "source": "example.com/test/fake",
            "path": provider,
            "configuration": {"directory": directory.to_string_lossy()},
        }},
        "resources": declared,
    }))
    .unwrap()
}

/// What a run manages and where its provider and files live.
#[derive(Clone, Copy)]
struct Workload<'a> {
    provider: &'a str,
    directory: &'a std::path::Path,
    resources: usize,
}

fn engine(store: &Arc<dyn StateStore>, workload: Workload<'_>) -> InfrastructureEngine {
    let Workload {
        provider,
        directory,
        resources,
    } = workload;
    InfrastructureEngine::new(EngineSetup {
        tenant: tenant(),
        store: Arc::clone(store),
        infrastructure: infrastructure(provider, directory, resources),
        options: EngineOptions {
            project_directory: directory.to_path_buf(),
            plugin_cache_directory: None,
            withheld_environment_variables: Vec::new(),
            provider_environment_variables: BTreeMap::new(),
            unrecorded_directory: Some(directory.join("unrecorded")),
            cancellation: Cancellation::default(),
            locked_providers: BTreeMap::new(),
        },
    })
}

/// One run as the command makes it: open the state, take the lock, plan,
/// apply, release. Returns what each part took.
async fn run(server: &FakeS3, workload: Workload<'_>) -> TestResult<Vec<(&'static str, Duration)>> {
    let store: Arc<dyn StateStore> = Arc::new(store(server));
    let instance = ProjectInstance::try_new("services/web", "cuenv")?;
    let mut parts = Vec::new();
    let started = Instant::now();
    store.migrate().await?;
    parts.push(("state probe", started.elapsed()));

    let started = Instant::now();
    let lock = cuenv_infrastructure::StateLock::generate();
    store
        .acquire_lock(
            &tenant(),
            &cuenv_infrastructure::LockRequest {
                lock: &lock,
                holder: "speed",
                instance: Some(&instance),
            },
        )
        .await?;
    parts.push(("acquire lock", started.elapsed()));

    let mut engine = engine(&store, workload);
    let started = Instant::now();
    let plan = engine.plan(PlanMode::Apply).await?;
    parts.push(("plan", started.elapsed()));

    let started = Instant::now();
    engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
        .await?;
    parts.push(("apply", started.elapsed()));

    let started = Instant::now();
    store.unlock(&tenant(), &lock).await?;
    engine.shutdown().await;
    parts.push(("release lock", started.elapsed()));
    Ok(parts)
}

fn print(title: &str, parts: &[(&'static str, Duration)]) {
    println!("\n{title}");
    for (name, time) in parts {
        println!("  {name:<14} {time:>9.2?}");
    }
    println!(
        "  {:<14} {:>9.2?}",
        "total",
        parts.iter().map(|(_, time)| *time).sum::<Duration>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "timing harness; needs the fake provider binary"]
async fn speed_of_plan_and_apply() -> TestResult {
    let provider = std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
    let resources = usize::try_from(number("SPEED_RESOURCES", 20))?;
    let server = FakeS3::start().await?;
    let directory = tempfile::tempdir()?;
    std::fs::write(
        directory.path().join("latency-ms"),
        number("SPEED_PROVIDER_LATENCY_MS", 150).to_string(),
    )?;
    // Open the project's state once, as every run but the first finds it.
    server.set_latency(Duration::ZERO);
    let workload = |resources| Workload {
        provider: &provider,
        directory: directory.path(),
        resources,
    };
    run(&server, workload(0)).await?;
    server.set_latency(Duration::from_millis(number("SPEED_S3_LATENCY_MS", 60)));
    let heading = format!(
        "{resources} resources, provider {} ms per call, state {} ms round trip, writes paced 1 s",
        number("SPEED_PROVIDER_LATENCY_MS", 150),
        number("SPEED_S3_LATENCY_MS", 60)
    );
    print(
        &format!("create: {heading}"),
        &run(&server, workload(resources)).await?,
    );
    print(
        &format!("nothing to change: {heading}"),
        &run(&server, workload(resources)).await?,
    );
    Ok(())
}

/// A failure among independent resources, applied to an object store: the
/// others are recorded, nothing is left in flight, and the state is written
/// a few times, not twice for every resource.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the fake provider binary"]
async fn a_failed_create_beside_others_leaves_consistent_state() -> TestResult {
    let provider = std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
    let resources = 12;
    let server = FakeS3::start().await?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("fail-create-key-3"), "")?;
    let workload = Workload {
        provider: &provider,
        directory: directory.path(),
        resources,
    };
    let store: Arc<dyn StateStore> = Arc::new(store(&server));
    store.migrate().await?;
    let lock = cuenv_infrastructure::StateLock::generate();
    store
        .acquire_lock(
            &tenant(),
            &cuenv_infrastructure::LockRequest {
                lock: &lock,
                holder: "speed",
                instance: None,
            },
        )
        .await?;
    let mut engine = engine(&store, workload);
    let plan = engine.plan(PlanMode::Apply).await?;
    let before = server.requests().len();
    let applied = engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
        .await;
    assert!(applied.is_err(), "one create was meant to fail");
    let writes = server
        .requests()
        .iter()
        .skip(before)
        .filter(|request| request.method == "PUT" && request.key.ends_with("state.json"))
        .count();
    store.unlock(&tenant(), &lock).await?;
    engine.shutdown().await;
    let rows = store.list(&tenant()).await?;
    let recorded: Vec<_> = rows
        .iter()
        .filter(|row| row.address.resource_type != "cuenv_inflight")
        .collect();
    assert_eq!(recorded.len(), resources - 1);
    assert_eq!(rows.len(), recorded.len(), "a change was left in flight");
    assert!(writes <= 8, "{writes} writes of the state document");
    Ok(())
}
