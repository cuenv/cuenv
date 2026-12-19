//! End-to-end tests against real Terraform provider binaries.
//!
//! Ignored by default because they need provider executables (and,
//! optionally, a libSQL server). Run with:
//!
//! ```text
//! CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER=/path/terraform-provider-random_v3.7.2_x5 \
//! CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER=/path/terraform-provider-local_v2.9.1_x5 \
//! CUENV_INFRASTRUCTURE_TEST_TFE_PROVIDER=/path/terraform-provider-tfe_v0.81.0_x5 \
//! CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER=/path/terraform-provider-fake \
//! CUENV_INFRASTRUCTURE_TEST_SQLD=/path/sqld \
//! cargo test -p cuenv-infrastructure --test provider_end_to_end -- --ignored --nocapture
//! ```
//!
//! Each test starts its own server. `CUENV_INFRASTRUCTURE_TEST_TURSO_URL` uses a
//! database instead, and with neither the in-memory store is used.
//!
//! The fake provider lives in `tests/fake_provider`; build it with
//! `go build -o terraform-provider-fake .` in that directory. It reproduces
//! provider behaviours real providers show only occasionally: nested
//! attributes and blocks with computed children, JSON-encoded planned and
//! upgraded states, semantic equality, creates that fail part way, deletes
//! that fail or return the object, and creates that run until stopped.
//! `fake_lookup` journals read-only data source calls, returns scalar outputs,
//! and supports mutable results and sensitive error diagnostics.
//!
//! `installs_provider_from_registry` downloads from registry.terraform.io.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cuenv_infrastructure::secrets::{SecretFailure, SecretReference, SecretResolver, Secrets};
use cuenv_infrastructure::{
    Action, ApplyContext, ApplyEvent, Cancellation, ConditionalPut, EngineOptions, EngineSetup,
    InfrastructureEngine, InfrastructureError, LockRequest, MemoryStateStore, Plan, PlanMode,
    PlanSummary, ProjectInstance, RecordVersion, StateLock, StateStore, TenantKey,
    TursoConfiguration, TursoStateStore,
};
use cuenv_manifest::manifest::Infrastructure;
use serde_json::json;

#[path = "support/native_configuration.rs"]
mod native_configuration;
use native_configuration::{
    NativeConfiguration, native_data_source, native_ephemeral, native_resource,
};

#[path = "support/sqld.rs"]
mod sqld;
use sqld::Database;

type TestResult<Success = ()> = Result<Success, Box<dyn std::error::Error>>;

fn environment_path(name: &str) -> TestResult<String> {
    std::env::var(name).map_err(|_| format!("{name} must point at a provider binary").into())
}

/// Desired configuration: a pet, plus a file holding `file_content` when set.
struct Desired<'path> {
    file: &'path Path,
    file_content: Option<&'path str>,
    pet_length: u32,
}

fn infrastructure(desired: &Desired<'_>) -> TestResult<Infrastructure> {
    let mut resources = json!({
        "pet": {"type": "random_pet", "configuration": {"length": desired.pet_length, "separator": "-"}},
    });
    if let Some(content) = desired.file_content {
        resources["greeting"] = json!({
            "type": "local_file",
            "dependsOn": ["pet"],
            "configuration": {"filename": desired.file.to_string_lossy(), "content": content},
        });
    }
    Ok(serde_json::from_value(json!({
        "state": {"turso": {"url": "http://unused"}},
        "providers": {
            "random": {"source": "hashicorp/random", "path": environment_path("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?},
            "local": {"source": "hashicorp/local", "path": environment_path("CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER")?},
        },
        "resources": resources,
    }))?)
}

/// The store a test uses, and the database behind it, which has to outlive it.
async fn store() -> TestResult<(Arc<dyn StateStore>, Option<Database>)> {
    let database = Database::configured()?;
    let store: Arc<dyn StateStore> = match &database {
        Some(database) => Arc::new(TursoStateStore::try_new(TursoConfiguration {
            url: database.url().to_owned(),
            authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
        })?),
        None => Arc::new(MemoryStateStore::new()),
    };
    store.migrate().await?;
    Ok((store, database))
}

/// Removes a tenant's rows (resources, lock and owner) from the database
/// `CUENV_INFRASTRUCTURE_TEST_TURSO_URL` names when dropped, so a test that fails
/// halfway, or never destroys what it created, leaves nothing behind there. A
/// database of the test's own goes when the test does.
struct TenantCleanup {
    tenant: TenantKey,
}

impl TenantCleanup {
    fn new(tenant: &TenantKey) -> Self {
        Self {
            tenant: tenant.clone(),
        }
    }

    async fn purge(url: &str, token: Option<&str>, tenant: &TenantKey) -> TestResult {
        let arguments: Vec<serde_json::Value> = [
            tenant.module_path(),
            tenant.project(),
            tenant.environment().unwrap_or(""),
        ]
        .iter()
        .map(|value| json!({"type": "text", "value": value}))
        .collect();
        let mut requests: Vec<serde_json::Value> = [
            "cuenv_infrastructure_resources",
            "cuenv_infrastructure_locks",
            "cuenv_infrastructure_owners",
        ]
        .iter()
        .map(|table| {
            json!({"type": "execute", "stmt": {
                "sql": format!(
                    "DELETE FROM {table} WHERE module_path = ? AND project = ? AND environment = ?"
                ),
                "args": arguments,
            }})
        })
        .collect();
        requests.push(json!({"type": "close"}));
        // A database that has stopped answering must not hold up the test's result.
        let mut request = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?
            .post(format!("{}/v2/pipeline", url.trim_end_matches('/')))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&json!({"requests": requests}))?);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await?.error_for_status()?;
        Ok(())
    }
}

impl Drop for TenantCleanup {
    fn drop(&mut self) {
        let Ok(url) = std::env::var("CUENV_INFRASTRUCTURE_TEST_TURSO_URL") else {
            return;
        };
        let token = std::env::var("TURSO_AUTH_TOKEN").ok();
        let tenant = self.tenant.clone();
        // A runtime of its own: the test's runtime may be shutting down.
        let cleaned = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(Self::purge(&url, token.as_deref(), &tenant))
                .map_err(|error| error.to_string())
        })
        .join();
        // A cleanup that fails leaves rows behind, which the next run's
        // tenants do not collide with; the test's own result stands.
        drop(cleaned);
    }
}

fn engine_options(project_directory: &Path, cancellation: &Cancellation) -> EngineOptions {
    EngineOptions {
        project_directory: project_directory.to_path_buf(),
        plugin_cache_directory: None,
        withheld_environment_variables: vec!["TURSO_AUTH_TOKEN".to_string()],
        provider_environment_variables: BTreeMap::new(),
        unrecorded_directory: Some(project_directory.join("unrecorded")),
        cancellation: cancellation.clone(),
        locked_providers: BTreeMap::new(),
    }
}

/// One plan and apply of [`plan_and_apply`].
struct Convergence<'convergence> {
    store: &'convergence Arc<dyn StateStore>,
    tenant: &'convergence TenantKey,
    desired: &'convergence Desired<'convergence>,
    mode: PlanMode,
}

async fn plan_and_apply(convergence: &Convergence<'_>) -> TestResult<Plan> {
    let Convergence {
        store,
        tenant,
        desired,
        mode,
    } = convergence;
    let project = tempfile::tempdir()?;
    let mut engine = InfrastructureEngine::new(EngineSetup {
        tenant: (*tenant).clone(),
        store: Arc::clone(store),
        infrastructure: infrastructure(desired)?,
        options: engine_options(project.path(), &Cancellation::default()),
    });
    let lock = store.lock(tenant, "provider_end_to_end").await?;
    let plan = engine.plan(*mode).await?;
    // Planning twice against unchanged state yields the same digest.
    assert_eq!(engine.plan(*mode).await?.digest(), plan.digest());
    engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
        .await?;
    // Applying the same plan again is refused: its records are stale now.
    if plan.has_work() {
        assert!(matches!(
            engine
                .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
                .await,
            Err(InfrastructureError::PlanOutdated { .. })
        ));
    }
    store.unlock(tenant, &lock).await?;
    engine.shutdown().await;
    Ok(plan)
}

fn actions(plan: &Plan) -> Vec<(String, Action)> {
    plan.changes
        .iter()
        .map(|change| (change.address.to_string(), change.action))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Terraform provider binaries; see module documentation"]
async fn managed_resource_lifecycle() -> TestResult {
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("greeting.txt");
    let desired = |file_content, pet_length| Desired {
        file: &file,
        file_content,
        pet_length,
    };
    let (store, _database) = store().await?;
    let run = uuid::Uuid::new_v4().to_string();
    let tenant = TenantKey::try_new(format!("example.com/end-to-end-{run}@v0"), "web")?;
    let neighbour = TenantKey::try_new(format!("example.com/end-to-end-{run}"), "api")?;
    let _cleanup = (TenantCleanup::new(&tenant), TenantCleanup::new(&neighbour));

    // Create both resources, dependency first.
    let plan = plan_and_apply(&Convergence {
        store: &store,
        tenant: &tenant,
        desired: &desired(Some("hello"), 2),
        mode: PlanMode::Apply,
    })
    .await?;
    assert_eq!(
        actions(&plan),
        vec![
            ("random_pet.pet".to_string(), Action::Create),
            ("local_file.greeting".to_string(), Action::Create),
        ]
    );
    assert_eq!(std::fs::read_to_string(&file)?, "hello");
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 2);
    let pet = rows
        .iter()
        .find(|row| row.address.name == "pet")
        .ok_or("pet not recorded")?;
    assert_eq!(
        pet.provider_source,
        "registry.terraform.io/hashicorp/random"
    );
    let pet_identifier = pet.state["id"].as_str().ok_or("no id")?.to_string();
    assert_eq!(pet_identifier.split('-').count(), 2);

    // The same project name under another module sees nothing.
    assert_eq!(
        store.list(&neighbour).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );

    // Re-planning unchanged configuration is a no-op with nothing to write.
    let plan = plan_and_apply(&Convergence {
        store: &store,
        tenant: &tenant,
        desired: &desired(Some("hello"), 2),
        mode: PlanMode::Apply,
    })
    .await?;
    assert!(!plan.has_work(), "expected no work: {:?}", actions(&plan));

    // Changing file content forces replacement (local_file is immutable).
    let plan = plan_and_apply(&Convergence {
        store: &store,
        tenant: &tenant,
        desired: &desired(Some("world"), 2),
        mode: PlanMode::Apply,
    })
    .await?;
    // Changes appear in the order apply runs them; unchanged resources last.
    assert_eq!(
        actions(&plan),
        vec![
            ("local_file.greeting".to_string(), Action::Replace),
            ("random_pet.pet".to_string(), Action::NoOp),
        ]
    );
    assert_eq!(std::fs::read_to_string(&file)?, "world");

    // Dropping a resource from configuration deletes it.
    let plan = plan_and_apply(&Convergence {
        store: &store,
        tenant: &tenant,
        desired: &desired(None, 3),
        mode: PlanMode::Apply,
    })
    .await?;
    assert_eq!(
        actions(&plan),
        vec![
            ("local_file.greeting".to_string(), Action::Delete),
            ("random_pet.pet".to_string(), Action::Replace),
        ]
    );
    assert!(!file.exists());
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0].state["id"].as_str(), Some(pet_identifier.as_str()));

    // Destroy removes everything the tenant owns.
    let plan = plan_and_apply(&Convergence {
        store: &store,
        tenant: &tenant,
        desired: &desired(None, 3),
        mode: PlanMode::Destroy,
    })
    .await?;
    assert_eq!(
        actions(&plan),
        vec![("random_pet.pet".to_string(), Action::Delete)]
    );
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a protocol 6 provider binary (CUENV_INFRASTRUCTURE_TEST_TFE_PROVIDER)"]
async fn protocol_6_provider_schema() -> TestResult {
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_TFE_PROVIDER")?;
    let cancellation = Cancellation::default();
    let client = cuenv_infrastructure::plugin::ProviderClient::launch(
        &cuenv_infrastructure::plugin::LaunchOptions {
            binary: Path::new(&binary),
            withheld_environment_variables: &[],
            provider_environment_variables: &BTreeMap::new(),
            cancellation: &cancellation,
        },
    )
    .await?;
    assert_eq!(
        client.protocol(),
        cuenv_infrastructure::plugin::Protocol::Version6
    );
    let (schema, _) = client.schema().await?;
    let organization = schema
        .resources
        .get("tfe_organization")
        .ok_or("tfe_organization missing")?;
    assert!(organization.block.attributes.contains_key("email"));
    client.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Terraform provider binaries; see module documentation"]
async fn generated_types_describe_real_provider_schemas() -> TestResult {
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;
    let cancellation = Cancellation::default();
    for (variable, source, resource) in [
        (
            "CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER",
            "hashicorp/random",
            "random_pet",
        ),
        (
            "CUENV_INFRASTRUCTURE_TEST_TFE_PROVIDER",
            "hashicorp/tfe",
            "tfe_organization",
        ),
        (
            "CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER",
            "cuenv/fake",
            "fake_nested",
        ),
    ] {
        let binary = environment_path(variable)?;
        let (schema, _) = cue_types::load_schema(Path::new(&binary), &cancellation).await?;
        let source = ProviderSource::parse(source)?;
        let types = cue_types::render(
            &schema,
            ProviderRelease {
                source: &source,
                version: "1.0.0",
            },
        )?;
        assert_eq!(types.schema_digest, cue_types::schema_digest(&schema));
        assert!(
            types.resource_types.iter().any(|name| name == resource),
            "{source}: {:?}",
            types.resource_types
        );
        let package = types
            .files
            .get(&Path::new("resources").join(resource).join("resource.cue"))
            .ok_or_else(|| format!("{source}: no package for {resource}"))?;
        assert!(package.contains("#Configuration: {"), "{package}");
        assert!(
            package.contains(&format!("type: \"{resource}\"")),
            "{package}"
        );
    }
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?;
    let (schema, _) = cue_types::load_schema(Path::new(&binary), &cancellation).await?;
    let source = ProviderSource::parse("hashicorp/random")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "1.0.0",
        },
    )?;
    let pet = types
        .files
        .get(Path::new("resources/random_pet/resource.cue"))
        .ok_or("no random_pet package")?;
    // Computed-only `id` is not configuration.
    assert!(pet.contains("\tlength?: number | #Number\n"), "{pet}");
    assert!(!pet.contains("\tid?:"), "{pet}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Terraform provider binaries; see module documentation"]
async fn a_provider_whose_schema_differs_from_its_generated_types_is_refused() -> TestResult {
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?;
    let cancellation = Cancellation::default();
    let (schema, _) =
        cuenv_infrastructure::cue_types::load_schema(Path::new(&binary), &cancellation).await?;
    let live = cuenv_infrastructure::cue_types::schema_digest(&schema);
    let stale = format!("sha256:{}", "0".repeat(64));
    let project = tempfile::tempdir()?;
    let tenant = TenantKey::try_new("example.com/schema-digest@v0", "web")?;
    for (digest, accepted) in [(live.as_str(), true), (stale.as_str(), false)] {
        let infrastructure: Infrastructure = serde_json::from_value(json!({
            "state": {"turso": {"url": "http://unused"}},
            "providers": {
                "random": {"source": "hashicorp/random", "path": binary, "schemaDigest": digest},
            },
            "resources": {"pet": {"type": "random_pet", "configuration": {"length": 2}}},
        }))?;
        let mut engine = InfrastructureEngine::new(EngineSetup {
            tenant: tenant.clone(),
            store: Arc::new(MemoryStateStore::new()),
            infrastructure,
            options: engine_options(project.path(), &cancellation),
        });
        let result = engine.plan(PlanMode::Apply).await;
        engine.shutdown().await;
        match (result, accepted) {
            (Ok(_), true) => {}
            (Err(error), false) => assert!(
                error.to_string().contains("were generated from schema"),
                "{error}"
            ),
            (outcome, _) => return Err(format!("{digest}: unexpected {outcome:?}").into()),
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_generated_types_describe_configuration_and_outputs() -> TestResult {
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
    let (schema, _) = cue_types::load_schema(Path::new(&binary), &Cancellation::default()).await?;
    let lookup = schema
        .data_sources
        .get("fake_lookup")
        .ok_or("lookup schema missing")?;
    assert!(lookup.block.attributes["secret_value"].sensitive);
    let source = ProviderSource::parse("example.com/test/fake")?;
    let generated = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    assert_eq!(generated.data_source_types, ["fake_groups", "fake_lookup"]);
    let package = generated
        .files
        .get(Path::new("data/fake_lookup/data_source.cue"))
        .ok_or("data source package missing")?;
    for declaration in [
        "#DataSource: {",
        "#Configuration: {",
        "#Outputs: {",
        "type: \"fake_lookup\"",
        "outputs: #Outputs",
    ] {
        assert!(package.contains(declaration), "{package}");
    }
    assert!(package.contains("name!: string"), "{package}");
    for output in [
        "value: {type: \"string\", ...}",
        "secret_value: {type: \"string\", ...}",
        "length: {type: \"number\", ...}",
        "found: {type: \"bool\", ...}",
    ] {
        assert!(package.contains(output), "{package}");
    }
    assert!(
        !package.contains("value?:"),
        "computed outputs must not become configuration: {package}"
    );
    let groups = generated
        .files
        .get(Path::new("data/fake_groups/data_source.cue"))
        .ok_or("groups data source package missing")?;
    assert!(
        groups.contains("\tresult: {type: \"list\", ...}"),
        "list outputs are read through #Select: {groups}"
    );
    Ok(())
}

/// The real Local provider uses protocol 5; the fake exercises protocol 6.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Local provider (CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER)"]
async fn local_data_source_protocol_five_reads_feed_managed_resources() -> TestResult {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.txt");
    let destination = directory.path().join("destination.txt");
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER")?;
    let cancellation = Cancellation::default();
    let client = cuenv_infrastructure::plugin::ProviderClient::launch(
        &cuenv_infrastructure::plugin::LaunchOptions {
            binary: Path::new(&binary),
            withheld_environment_variables: &[],
            provider_environment_variables: &BTreeMap::new(),
            cancellation: &cancellation,
        },
    )
    .await?;
    assert_eq!(
        client.protocol(),
        cuenv_infrastructure::plugin::Protocol::Version5
    );
    let (schema, _) = client.schema().await?;
    assert!(schema.data_sources.contains_key("local_file"));
    client.shutdown().await;

    let (store, _database) = store().await?;
    let tenant = TenantKey::try_new(
        format!("example.com/local-data-{}", uuid::Uuid::new_v4()),
        "web",
    )?;
    let _cleanup = TenantCleanup::new(&tenant);
    let mut infrastructure = json!({
        "state": {"turso": {"url": "http://unused"}},
        "providers": {"local": {"source": "hashicorp/local", "path": binary}},
        "data": {"input": {"type": "local_file", "configuration": {"filename": source}}},
        "resources": {"output": {"type": "local_file", "configuration": {
            "filename": destination,
            "content": native_data_source("local_file.input", "content"),
        }}},
    });
    let evaluator = Arc::new(NativeConfiguration::lower(&mut infrastructure)?);
    let infrastructure: Infrastructure = serde_json::from_value(infrastructure)?;
    for content in ["first read", "fresh read"] {
        std::fs::write(&source, content)?;
        let mut engine = InfrastructureEngine::new(EngineSetup {
            tenant: tenant.clone(),
            store: Arc::clone(&store),
            infrastructure: infrastructure.clone(),
            options: engine_options(directory.path(), &cancellation),
        });
        engine.set_configuration_evaluator(evaluator.clone());
        let lock = store.lock(&tenant, "local data source").await?;
        let plan = engine.plan(PlanMode::Apply).await?;
        engine
            .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
            .await?;
        store.unlock(&tenant, &lock).await?;
        engine.shutdown().await;
        assert_eq!(std::fs::read_to_string(&destination)?, content);
        let rows = store.list(&tenant).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].address.to_string(), "local_file.output");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads from registry.terraform.io"]
async fn installs_provider_from_registry() -> TestResult {
    let cache = tempfile::tempdir()?;
    let installer =
        cuenv_infrastructure::registry::ProviderInstaller::try_new(cache.path().to_path_buf())?;
    let source = cuenv_infrastructure::registry::ProviderSource::parse("hashicorp/random")?;
    let binary = installer.ensure(&source, "3.7.2").await?;
    assert!(binary.starts_with(cache.path()));
    // Second call is served from the cache.
    assert_eq!(installer.ensure(&source, "3.7.2").await?, binary);
    let cancellation = Cancellation::default();
    let client = cuenv_infrastructure::plugin::ProviderClient::launch(
        &cuenv_infrastructure::plugin::LaunchOptions {
            binary: &binary,
            withheld_environment_variables: &[],
            provider_environment_variables: &BTreeMap::new(),
            cancellation: &cancellation,
        },
    )
    .await?;
    assert_eq!(
        client.protocol(),
        cuenv_infrastructure::plugin::Protocol::Version5
    );
    client.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sqld (CUENV_INFRASTRUCTURE_TEST_SQLD)"]
async fn turso_recovery_refuses_recreated_records_at_the_same_serial() -> TestResult {
    let database = Database::start()?;
    let state = TursoStateStore::try_new(TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    })?;
    state.migrate().await?;
    let backend_identity = state
        .recovery_identity()
        .ok_or("missing backend identity")?;
    for environment in [None, Some("Dev")] {
        let module = format!("example.com/recovery-generation-{}", uuid::Uuid::new_v4());
        let tenant = if let Some(environment) = environment {
            TenantKey::with_environment(module, "web", environment)?
        } else {
            TenantKey::try_new(module, "web")?
        };
        let _cleanup = TenantCleanup::new(&tenant);
        let directory = tempfile::tempdir()?;
        let unrecorded = cuenv_infrastructure::UnrecordedStore::at(directory.path())
            .with_backend_identity(&backend_identity)?;
        let lock = state.lock(&tenant, "generation recovery").await?;
        let original = cuenv_infrastructure::ManagedResource {
            sensitive_attributes: Vec::new(),
            address: cuenv_infrastructure::ResourceAddress::new("random_pet", "pet"),
            provider: "random".into(),
            provider_source: "registry.terraform.io/hashicorp/random".into(),
            schema_version: 0,
            state: json!({"id": "original"}),
            private: Vec::new(),
            dependencies: Vec::new(),
            tainted: false,
            identity: None,
            serial: 0,
            generation: uuid::Uuid::nil(),
        };
        state.put(&tenant, &lock, &original).await?;
        let previous = state.list(&tenant).await?[0].clone();
        let pending = cuenv_infrastructure::ManagedResource {
            state: json!({"id": "pending"}),
            ..original.clone()
        };
        unrecorded.save(
            &tenant,
            &ConditionalPut {
                resource: &pending,
                expected: RecordVersion::of(Some(&previous)),
            },
            None,
        )?;
        state.delete(&tenant, &lock, &original.address).await?;
        state
            .put(
                &tenant,
                &lock,
                &cuenv_infrastructure::ManagedResource {
                    state: json!({"id": "new"}),
                    ..original.clone()
                },
            )
            .await?;
        let recreated = state.list(&tenant).await?[0].clone();
        assert_eq!(previous.serial, recreated.serial);
        assert_ne!(previous.generation, recreated.generation);
        let recovered = unrecorded
            .recover(
                &state,
                &tenant,
                &cuenv_infrastructure::RecoverOptions {
                    lock: &lock,
                    overrides: cuenv_infrastructure::RecoverOverrides::default(),
                },
            )
            .await;
        assert!(matches!(
            recovered,
            Err(InfrastructureError::StateChanged { .. })
        ));
        assert_eq!(state.list(&tenant).await?, vec![recreated]);
        assert_eq!(unrecorded.list(&tenant)?.len(), 1);
        state.delete(&tenant, &lock, &original.address).await?;
        // Identical content from an independent insertion cannot acknowledge
        // an absent-record recovery whose response may have been lost.
        let independent_directory = tempfile::tempdir()?;
        let independent_saved =
            cuenv_infrastructure::UnrecordedStore::at(independent_directory.path())
                .with_backend_identity(&backend_identity)?;
        independent_saved.save(
            &tenant,
            &ConditionalPut {
                resource: &original,
                expected: RecordVersion::Absent,
            },
            None,
        )?;
        let pending = independent_saved.list(&tenant)?[0].record.clone();
        state.put(&tenant, &lock, &pending).await?;
        let independent = state.list(&tenant).await?[0].clone();
        assert!(independent.same_content(&pending));
        assert_ne!(independent.generation, pending.generation);
        let recovered = independent_saved
            .recover(
                &state,
                &tenant,
                &cuenv_infrastructure::RecoverOptions {
                    lock: &lock,
                    overrides: cuenv_infrastructure::RecoverOverrides::default(),
                },
            )
            .await;
        assert!(matches!(
            recovered,
            Err(InfrastructureError::StateChanged { .. })
        ));
        assert_eq!(state.list(&tenant).await?, vec![independent]);
        assert_eq!(independent_saved.list(&tenant)?.len(), 1);
        state.delete(&tenant, &lock, &original.address).await?;
        state.unlock(&tenant, &lock).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sqld (CUENV_INFRASTRUCTURE_TEST_SQLD)"]
async fn turso_store_round_trips_records() -> TestResult {
    let database = Database::start()?;
    let store = TursoStateStore::try_new(TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    })?;
    store.migrate().await?;
    let run = uuid::Uuid::new_v4().to_string();
    let tenant = TenantKey::try_new(format!("example.com/store-{run}"), "web")?;
    let _cleanup = TenantCleanup::new(&tenant);
    let record = cuenv_infrastructure::ManagedResource {
        sensitive_attributes: vec!["id".to_string()],
        address: cuenv_infrastructure::ResourceAddress::new("random_pet", "pet"),
        provider: "random".into(),
        provider_source: "registry.terraform.io/hashicorp/random".into(),
        schema_version: 2,
        state: json!({"id": "happy-otter", "nested": {"list": [1, 2]}}),
        // Lengths 1..=3 exercise every base64 padding case.
        private: vec![0, 255, 7, 42, 1],
        dependencies: vec!["other".into()],
        tainted: true,
        identity: Some(json!({"name": "a-b"})),
        serial: 0,
        generation: uuid::Uuid::nil(),
    };
    // The caller chooses the lock identifier before acquiring it.
    let chosen = StateLock::generate();
    let lock = store
        .acquire_lock(
            &tenant,
            &LockRequest {
                lock: &chosen,
                holder: "round trip",
                instance: None,
            },
        )
        .await?;
    assert_eq!(lock, chosen);
    assert_eq!(
        store
            .current_lock(&tenant)
            .await?
            .ok_or("no lock")?
            .identifier(),
        Some(chosen.lock_identifier.as_str())
    );
    store.put(&tenant, &lock, &record).await?;
    let mut updated = record.clone();
    updated.private = vec![9];
    store.put(&tenant, &lock, &updated).await?;
    let stored = store.list(&tenant).await?;
    assert_eq!(stored.len(), 1);
    assert!(stored[0].same_content(&updated));
    assert_eq!(stored[0].serial, 2);

    // Conditional writes compare the serial.
    let mut newer = updated.clone();
    newer.private = vec![10];
    let stale = store
        .put_if_unchanged(
            &tenant,
            &lock,
            &ConditionalPut {
                resource: &newer,
                expected: RecordVersion::Generation {
                    generation: stored[0].generation,
                    serial: 1,
                },
            },
        )
        .await;
    assert!(
        matches!(&stale, Err(InfrastructureError::StateChanged { address, .. }) if address == "random_pet.pet"),
        "{stale:?}"
    );
    store
        .put_if_unchanged(
            &tenant,
            &lock,
            &ConditionalPut {
                resource: &newer,
                expected: RecordVersion::of(Some(&stored[0])),
            },
        )
        .await?;
    assert_eq!(store.list(&tenant).await?[0].serial, 3);
    let absent = cuenv_infrastructure::ManagedResource {
        address: cuenv_infrastructure::ResourceAddress::new("random_pet", "other"),
        generation: uuid::Uuid::new_v4(),
        ..newer.clone()
    };
    let conditional_absent = ConditionalPut {
        resource: &absent,
        expected: RecordVersion::Absent,
    };
    store
        .put_if_unchanged(&tenant, &lock, &conditional_absent)
        .await?;
    // Repeating the same write (a retry whose response was lost) succeeds;
    // a different record expecting no record is refused.
    store
        .put_if_unchanged(&tenant, &lock, &conditional_absent)
        .await?;
    let different = cuenv_infrastructure::ManagedResource {
        private: vec![11],
        ..absent.clone()
    };
    assert!(matches!(
        store
            .put_if_unchanged(
                &tenant,
                &lock,
                &ConditionalPut {
                    resource: &different,
                    expected: RecordVersion::Absent,
                },
            )
            .await,
        Err(InfrastructureError::StateChanged { .. })
    ));
    store.delete(&tenant, &lock, &absent.address).await?;

    // A lock taken by an instance records it as the last writer; a lock
    // taken without one keeps it.
    let root = ProjectInstance::try_new(".", "web")?;
    let moved = ProjectInstance::try_new("services/web", "web")?;
    assert_eq!(store.last_writer(&tenant).await?, None);
    store.unlock(&tenant, &lock).await?;
    for (writer, expected) in [(Some(&root), &root), (None, &root), (Some(&moved), &moved)] {
        let taken = StateLock::generate();
        store
            .acquire_lock(
                &tenant,
                &LockRequest {
                    lock: &taken,
                    holder: "test",
                    instance: writer,
                },
            )
            .await?;
        assert_eq!(
            &store
                .last_writer(&tenant)
                .await?
                .ok_or("no writer")?
                .instance,
            expected
        );
        store.unlock(&tenant, &taken).await?;
    }
    let lock = store.lock(&tenant, "test").await?;

    store.delete(&tenant, &lock, &updated.address).await?;
    store.unlock(&tenant, &lock).await?;
    assert!(matches!(
        store.put(&tenant, &lock, &updated).await,
        Err(InfrastructureError::LockLost { .. })
    ));
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Fake provider
// ---------------------------------------------------------------------------

fn ordered_resources(suffix: &str) -> serde_json::Value {
    json!({
        "parent": {"type": "fake_ordered", "configuration": {"name": format!("parent-{suffix}")}},
        "dependent": {"type": "fake_ordered", "dependsOn": ["parent"], "configuration": {
            "name": format!("dependent-{suffix}"), "parent_name": format!("parent-{suffix}")
        }},
    })
}

/// The fake provider refuses to delete a parent while its dependent is
/// attached. Terraform deletes before it updates (the creators-to-destroyers
/// edge), so removing a parent and the dependent's reference to it in one
/// change stops at the refused delete: nothing changes, nothing is lost, and
/// the change goes through in two steps.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_removing_a_parent_and_detaching_its_dependent_in_one_change_stops_safely()
-> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let detached = json!({
        "dependent": {"type": "fake_ordered", "configuration": {"name": "dependent-old"}},
    });
    let run = fake.converge(&detached, PlanMode::Apply).await?;
    assert_eq!(
        actions(&run.plan),
        vec![
            ("fake_ordered.parent".to_string(), Action::Delete),
            ("fake_ordered.dependent".to_string(), Action::Update),
        ]
    );
    let error = run.applied.expect_err("the parent's delete is refused");
    assert_eq!(failed_addresses(&error), ["fake_ordered.parent"]);
    assert_eq!(skipped_addresses(&error), ["fake_ordered.dependent"]);
    assert!(fake.journal().is_empty(), "{}", fake.journal());
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        fake.record("dependent").await?.dependencies,
        vec!["fake_ordered.parent"]
    );

    // Step one: keep the parent and detach the dependent.
    let kept = json!({
        "parent": {"type": "fake_ordered", "configuration": {"name": "parent-old"}},
        "dependent": {"type": "fake_ordered", "configuration": {"name": "dependent-old"}},
    });
    let result = fake.converge(&kept, PlanMode::Apply).await?.applied?;
    assert_eq!(result.update, 1);
    assert_eq!(
        fake.record("dependent").await?.dependencies,
        [] as [String; 0]
    );
    // Step two: remove the parent.
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let result = fake.converge(&detached, PlanMode::Apply).await?.applied?;
    assert_eq!(result.delete, 1);
    assert_eq!(
        fake.journal().lines().collect::<Vec<_>>(),
        vec!["ordered: Delete name=parent-old"]
    );
    fake.converge(&detached, PlanMode::Destroy).await?.applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_replacing_a_parent_and_detaching_its_dependent_in_one_change_stops_safely()
-> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let detached = json!({
        "parent": {"type": "fake_ordered", "configuration": {"name": "parent-new"}},
        "dependent": {"type": "fake_ordered", "configuration": {"name": "dependent-old"}},
    });
    let run = fake.converge(&detached, PlanMode::Apply).await?;
    let error = run.applied.expect_err("the parent's delete is refused");
    assert_eq!(failed_addresses(&error), ["fake_ordered.parent"]);
    // The parent was not deleted, so it is not reported as deleted and not
    // recreated, and its create did not run.
    assert_eq!(uncreated_in_error(&error), [] as [String; 0]);
    assert_eq!(uncreated_addresses(&run.events), [] as [String; 0]);
    assert!(fake.journal().is_empty(), "{}", fake.journal());
    assert_eq!(fake.record("parent").await?.state["name"], "parent-old");

    // Step one: detach the dependent from the parent that stays.
    let kept = json!({
        "parent": {"type": "fake_ordered", "configuration": {"name": "parent-old"}},
        "dependent": {"type": "fake_ordered", "configuration": {"name": "dependent-old"}},
    });
    fake.converge(&kept, PlanMode::Apply).await?.applied?;
    // Step two: replace the parent.
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let result = fake.converge(&detached, PlanMode::Apply).await?.applied?;
    assert_eq!(result.replace, 1);
    assert_eq!(
        fake.journal().lines().collect::<Vec<_>>(),
        vec![
            "ordered: Delete name=parent-old",
            "ordered: Create name=parent-new",
        ]
    );
    fake.converge(&detached, PlanMode::Destroy).await?.applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_failed_detachment_retains_old_edges_for_safe_destroy() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    fake.set_flag("fail-ordered-update")?;
    let desired = json!({
        "parent": {"type": "fake_ordered", "configuration": {"name": "parent-old"}},
        "dependent": {"type": "fake_ordered", "configuration": {"name": "dependent-old"}},
    });
    assert!(
        fake.converge(&desired, PlanMode::Apply)
            .await?
            .applied
            .is_err()
    );
    let rows = fake.store.list(&fake.tenant).await?;
    let dependent = rows
        .iter()
        .find(|row| row.address.name == "dependent")
        .ok_or("missing dependent")?;
    assert_eq!(dependent.dependencies, vec!["fake_ordered.parent"]);
    assert_eq!(dependent.state["parent_name"], "parent-old");
    fake.clear_flag("fail-ordered-update")?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    fake.converge(&desired, PlanMode::Destroy).await?.applied?;
    assert_eq!(
        fake.journal().lines().collect::<Vec<_>>(),
        vec![
            "ordered: Delete name=dependent-old",
            "ordered: Delete name=parent-old",
        ]
    );
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_dependent_replacements_destroy_in_reverse_and_create_forward() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    let journal_file = fake.directory.path().join("journal.log");
    std::fs::write(&journal_file, "")?;
    let replaced = fake
        .converge(&ordered_resources("new"), PlanMode::Apply)
        .await?;
    assert_eq!(replaced.applied?.replace, 2);
    assert_eq!(
        fake.journal().lines().collect::<Vec<_>>(),
        vec![
            "ordered: Delete name=dependent-old",
            "ordered: Delete name=parent-old",
            "ordered: Create name=parent-new",
            "ordered: Create name=dependent-new",
        ]
    );
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| {
        row.state["name"]
            .as_str()
            .is_some_and(|name| name.ends_with("-new"))
    }));
    fake.converge(&ordered_resources("new"), PlanMode::Destroy)
        .await?
        .applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_failed_dependent_delete_keeps_the_parent_and_both_records() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    fake.set_flag("fail-ordered-delete")?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let replaced = fake
        .converge(&ordered_resources("new"), PlanMode::Apply)
        .await?;
    assert!(replaced.applied.is_err());
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| {
        row.state["name"]
            .as_str()
            .is_some_and(|name| name.ends_with("-old"))
    }));
    assert!(!fake.journal().contains("Delete name=parent-old"));
    assert!(!fake.journal().contains("Create name=parent-new"));
    assert_eq!(
        std::fs::read_to_string(fake.directory.path().join("ordered-parent"))?,
        "parent-old"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider binary"]
async fn fake_stop_during_dependent_delete_records_it_and_can_resume() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&ordered_resources("old"), PlanMode::Apply)
        .await?
        .applied?;
    fake.set_flag("slow-ordered-delete")?;
    let cancellation = Cancellation::default();
    let mut engine = fake.engine(&ordered_resources("new"), &cancellation)?;
    let lock = fake
        .store
        .lock(&fake.tenant, "replacement interrupt")
        .await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    let mut on_event = |_| {};
    let (applied, ()) = tokio::join!(
        engine.apply(&plan, ApplyContext { lock: &lock }, &mut on_event),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            cancellation.stop();
        }
    );
    assert!(matches!(
        applied,
        Err(InfrastructureError::Interrupted {
            completed: 0,
            total: 2
        })
    ));
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address.name, "parent");
    assert_eq!(rows[0].state["name"], "parent-old");
    assert!(!fake.directory.path().join("ordered-dependent").exists());
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    fake.converge(&ordered_resources("new"), PlanMode::Apply)
        .await?
        .applied?;
    let resumed = fake.store.list(&fake.tenant).await?;
    assert_eq!(resumed.len(), 2);
    assert!(resumed.iter().all(|row| {
        row.state["name"]
            .as_str()
            .is_some_and(|name| name.ends_with("-new"))
    }));
    Ok(())
}

/// One tenant driven through the fake provider, with its own journal and
/// flag directory.
struct Fake {
    directory: tempfile::TempDir,
    store: Arc<dyn StateStore>,
    tenant: TenantKey,
    /// The provider executable the engines launch.
    binary: String,
    /// Resolves secrets in the configuration of every engine from now on.
    secrets: Option<Arc<Secrets>>,
    _cleanup: TenantCleanup,
    _database: Option<Database>,
}

/// The outcome of one plan and apply.
struct Converged {
    plan: Plan,
    applied: Result<PlanSummary, InfrastructureError>,
    events: Vec<ApplyEvent>,
}

impl Fake {
    async fn new() -> TestResult<Self> {
        let run = uuid::Uuid::new_v4().to_string();
        let tenant = TenantKey::try_new(format!("example.com/fake-{run}"), "web")?;
        let (store, database) = store().await?;
        Ok(Self {
            directory: tempfile::tempdir()?,
            store,
            _cleanup: TenantCleanup::new(&tenant),
            tenant,
            binary: environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?,
            secrets: None,
            _database: database,
        })
    }

    /// Launch the fake provider through a link named `name` from now on;
    /// the provider changes behaviour by the name it is started as.
    #[cfg(unix)]
    fn launch_as(&mut self, name: &str) -> TestResult {
        let link = self.directory.path().join(name);
        if !link.exists() {
            std::os::unix::fs::symlink(
                environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?,
                &link,
            )?;
        }
        self.binary = link.to_string_lossy().into_owned();
        Ok(())
    }

    fn launch_default(&mut self) -> TestResult {
        self.binary = environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
        Ok(())
    }

    fn engine(
        &self,
        resources: &serde_json::Value,
        cancellation: &Cancellation,
    ) -> TestResult<InfrastructureEngine> {
        self.engine_configuration(&json!({"resources": resources}), cancellation)
    }

    fn engine_configuration(
        &self,
        configuration: &serde_json::Value,
        cancellation: &Cancellation,
    ) -> TestResult<InfrastructureEngine> {
        let mut infrastructure = json!({
            "state": {"turso": {"url": "http://unused"}},
            "providers": {"fake": {
                "source": "example.com/test/fake",
                "path": self.binary,
                "configuration": {"directory": self.directory.path().to_string_lossy()},
            }},
        });
        for (name, value) in configuration
            .as_object()
            .ok_or("expected configuration object")?
        {
            infrastructure[name] = value.clone();
        }
        let evaluator = Arc::new(NativeConfiguration::lower(&mut infrastructure)?);
        let infrastructure: Infrastructure = serde_json::from_value(infrastructure)?;
        let mut engine = InfrastructureEngine::new(EngineSetup {
            tenant: self.tenant.clone(),
            store: Arc::clone(&self.store),
            infrastructure,
            options: engine_options(self.directory.path(), cancellation),
        });
        if evaluator.has_references() {
            engine.set_configuration_evaluator(evaluator);
        }
        if let Some(secrets) = &self.secrets {
            engine.set_secrets(Arc::clone(secrets));
        }
        Ok(engine)
    }

    async fn plan(&self, resources: &serde_json::Value) -> TestResult<Plan> {
        self.plan_configuration(&json!({"resources": resources}))
            .await
    }

    async fn plan_configuration(&self, configuration: &serde_json::Value) -> TestResult<Plan> {
        let mut engine = self.engine_configuration(configuration, &Cancellation::default())?;
        let plan = engine.plan(PlanMode::Apply).await;
        engine.shutdown().await;
        Ok(plan?)
    }

    async fn converge(
        &self,
        resources: &serde_json::Value,
        mode: PlanMode,
    ) -> TestResult<Converged> {
        self.converge_configuration(&json!({"resources": resources}), mode)
            .await
    }

    async fn converge_configuration(
        &self,
        configuration: &serde_json::Value,
        mode: PlanMode,
    ) -> TestResult<Converged> {
        let mut engine = self.engine_configuration(configuration, &Cancellation::default())?;
        let lock = self.store.lock(&self.tenant, "fake").await?;
        let planned = engine.plan(mode).await;
        let converged = match planned {
            Ok(plan) => {
                let mut events = Vec::new();
                let applied = engine
                    .apply(&plan, ApplyContext { lock: &lock }, &mut |event| {
                        events.push(event);
                    })
                    .await;
                Ok(Converged {
                    plan,
                    applied,
                    events,
                })
            }
            Err(error) => Err(error),
        };
        self.store.unlock(&self.tenant, &lock).await?;
        engine.shutdown().await;
        Ok(converged?)
    }

    async fn import(
        &self,
        resources: &serde_json::Value,
        identifier: &str,
    ) -> TestResult<Result<Vec<String>, InfrastructureError>> {
        let mut engine = self.engine(resources, &Cancellation::default())?;
        let lock = self.store.lock(&self.tenant, "fake import").await?;
        let address = cuenv_infrastructure::ResourceAddress::new("fake_plain", "thing");
        let imported = engine.import(&address, identifier, &lock).await;
        self.store.unlock(&self.tenant, &lock).await?;
        engine.shutdown().await;
        Ok(imported)
    }

    fn set_import_response(&self, response: &serde_json::Value) -> TestResult {
        std::fs::write(
            self.directory.path().join("import-response.json"),
            serde_json::to_vec(response)?,
        )?;
        Ok(())
    }

    fn set_flag(&self, name: &str) -> TestResult {
        std::fs::write(self.directory.path().join(name), b"")?;
        Ok(())
    }

    fn clear_flag(&self, name: &str) -> TestResult {
        std::fs::remove_file(self.directory.path().join(name))?;
        Ok(())
    }

    fn journal(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("journal.log")).unwrap_or_default()
    }

    async fn record(&self, name: &str) -> TestResult<cuenv_infrastructure::ManagedResource> {
        Ok(self
            .store
            .list(&self.tenant)
            .await?
            .into_iter()
            .find(|row| row.address.name == name)
            .ok_or_else(|| format!("{name} is not recorded"))?)
    }
}

/// Refuses verification once a chosen output is known, as CUE does for a real
/// output that changes configuration no native reference accounts for.
struct RefusingVerification {
    declared: Vec<cuenv_infrastructure::references::OutputIdentity>,
    refused: Option<cuenv_infrastructure::references::OutputIdentity>,
    seen: std::sync::Mutex<Vec<Vec<cuenv_infrastructure::references::OutputIdentity>>>,
}

impl cuenv_infrastructure::references::ConfigurationEvaluator for RefusingVerification {
    fn references(&self) -> &[cuenv_infrastructure::references::NativeReference] {
        &[]
    }

    fn declared_outputs(&self) -> &[cuenv_infrastructure::references::OutputIdentity] {
        &self.declared
    }

    fn declared_output_type(
        &self,
        _identity: &cuenv_infrastructure::references::OutputIdentity,
    ) -> Option<cuenv_manifest::manifest::InfrastructureOutputType> {
        None
    }

    fn verify(
        &self,
        input: &cuenv_infrastructure::references::ConfigurationVerification<'_>,
    ) -> cuenv_infrastructure::Result<()> {
        self.seen
            .lock()
            .map_err(|_| InfrastructureError::configuration("test verification poisoned"))?
            .push(input.sources.keys().cloned().collect());
        match &self.refused {
            Some(refused) if input.sources.contains_key(refused) => Err(
                InfrastructureError::configuration("real outputs changed the configuration"),
            ),
            _ => Ok(()),
        }
    }

    fn specialize(
        &self,
        _input: &cuenv_infrastructure::references::ConfigurationSpecialization<'_>,
    ) -> cuenv_infrastructure::Result<cuenv_infrastructure::references::SpecializedConfiguration>
    {
        Err(InfrastructureError::configuration(
            "this evaluator has no references to specialize",
        ))
    }
}

fn declared_output(
    resource_type: &str,
    name: &str,
    attribute: &str,
) -> cuenv_infrastructure::references::OutputIdentity {
    cuenv_infrastructure::references::OutputIdentity {
        source: cuenv_infrastructure::references::SourceAddress::Resource(
            cuenv_infrastructure::ResourceAddress::new(resource_type, name),
        ),
        attribute: attribute.into(),
    }
}

fn plain_output(name: &str) -> cuenv_infrastructure::references::OutputIdentity {
    declared_output("fake_plain", name, "id")
}

impl Fake {
    /// Plan and apply with a verifying evaluator bound to the engine.
    async fn converge_verifying(
        &self,
        resources: &serde_json::Value,
        evaluator: Arc<RefusingVerification>,
    ) -> TestResult<Result<Converged, InfrastructureError>> {
        self.converge_configuration_verifying(&json!({"resources": resources}), evaluator)
            .await
    }

    async fn converge_configuration_verifying(
        &self,
        configuration: &serde_json::Value,
        evaluator: Arc<RefusingVerification>,
    ) -> TestResult<Result<Converged, InfrastructureError>> {
        let mut engine = self.engine_configuration(configuration, &Cancellation::default())?;
        engine.set_configuration_evaluator(evaluator);
        let lock = self.store.lock(&self.tenant, "fake").await?;
        let converged = match engine.plan(PlanMode::Apply).await {
            Ok(plan) => {
                let mut events = Vec::new();
                let applied = engine
                    .apply(&plan, ApplyContext { lock: &lock }, &mut |event| {
                        events.push(event);
                    })
                    .await;
                Ok(Converged {
                    plan,
                    applied,
                    events,
                })
            }
            Err(error) => Err(error),
        };
        self.store.unlock(&self.tenant, &lock).await?;
        engine.shutdown().await;
        Ok(converged)
    }
}

/// A real output that changes undeclared configuration stops the run before
/// anything later changes, and what already happened stays recorded.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_stops_before_later_changes() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "alpha": {"type": "fake_plain", "configuration": {"name": "alpha"}},
        "beta": {"type": "fake_plain", "configuration": {"name": "beta"}},
    });
    let evaluator = Arc::new(RefusingVerification {
        declared: vec![plain_output("alpha"), plain_output("beta")],
        refused: Some(plain_output("alpha")),
        seen: std::sync::Mutex::default(),
    });
    let converged = fake
        .converge_verifying(&resources, Arc::clone(&evaluator))
        .await?
        .map_err(|error| format!("nothing is known while planning: {error}"))?;
    let error = converged
        .applied
        .expect_err("verification must stop the run");
    assert!(
        error.to_string().contains("real outputs changed"),
        "{error}"
    );
    assert!(fake.record("alpha").await.is_ok(), "alpha happened");
    assert!(fake.record("beta").await.is_err(), "beta must not start");
    assert!(!fake.journal().contains("name=beta"), "{}", fake.journal());
    Ok(())
}

/// Outputs already in state are checked while planning, before any change.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_refuses_known_outputs_while_planning() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"alpha": {"type": "fake_plain", "configuration": {"name": "alpha"}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    let refusing = Arc::new(RefusingVerification {
        declared: vec![plain_output("alpha")],
        refused: Some(plain_output("alpha")),
        seen: std::sync::Mutex::default(),
    });
    let Err(error) = fake.converge_verifying(&resources, refusing).await? else {
        return Err("a known output must be refused while planning".into());
    };
    assert!(
        error.to_string().contains("real outputs changed"),
        "{error}"
    );
    assert!(
        !fake.journal().contains("ApplyResourceChange"),
        "{}",
        fake.journal()
    );
    Ok(())
}

/// A recorded output about to be replaced says nothing about what will be applied.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_ignores_outputs_about_to_change() -> TestResult {
    let fake = Fake::new().await?;
    let initial = json!({"alpha": {"type": "fake_plain", "configuration": {"name": "first"}}});
    fake.converge(&initial, PlanMode::Apply).await?.applied?;
    let changed = json!({"alpha": {"type": "fake_plain", "configuration": {"name": "second"}}});
    let evaluator = Arc::new(RefusingVerification {
        declared: vec![plain_output("alpha")],
        refused: None,
        seen: std::sync::Mutex::default(),
    });
    let converged = fake
        .converge_verifying(&changed, Arc::clone(&evaluator))
        .await?
        .map_err(|error| error.to_string())?;
    converged.applied?;
    let seen = evaluator
        .seen
        .lock()
        .map_err(|_| "test verification poisoned")?;
    // Once after the change and once as apply finishes: planning saw nothing to check.
    assert_eq!(
        seen.as_slice(),
        [vec![plain_output("alpha")], vec![plain_output("alpha")]]
    );
    Ok(())
}

/// Nothing starts after a refusal: a deferred read is a provider call too.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_stops_deferred_reads() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "resources": {
            "alpha": {"type": "fake_plain", "configuration": {"name": "alpha"}},
            "later": {"type": "fake_plain", "dependsOn": ["alpha"], "configuration": {"name": "later"}},
        },
        "data": {"lookup": {
            "type": "fake_lookup",
            "dependsOn": ["alpha"],
            "configuration": {"name": "after-refusal"},
        }},
    });
    let evaluator = Arc::new(RefusingVerification {
        declared: vec![plain_output("alpha")],
        refused: Some(plain_output("alpha")),
        seen: std::sync::Mutex::default(),
    });
    let converged = fake
        .converge_configuration_verifying(&configuration, evaluator)
        .await?
        .map_err(|error| format!("nothing is known while planning: {error}"))?;
    let error = converged
        .applied
        .expect_err("verification must stop the run");
    assert!(
        matches!(error, InfrastructureError::ApplyIncomplete(_)),
        "{error}"
    );
    let journal = fake.journal();
    assert!(journal.contains("Create name=alpha"), "{journal}");
    assert!(!journal.contains("Create name=later"), "{journal}");
    assert!(!journal.contains("after-refusal"), "{journal}");
    Ok(())
}

/// A declared scalar whose real value is a list can't reach CUE, so it is refused
/// rather than ignored, as soon as it exists and again while planning.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_refuses_a_non_scalar_output() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "alpha": {"type": "fake_dyn", "configuration": {"name": "alpha"}},
        "later": {"type": "fake_plain", "dependsOn": ["alpha"], "configuration": {"name": "later"}},
    });
    let evaluator = || {
        Arc::new(RefusingVerification {
            declared: vec![declared_output("fake_dyn", "alpha", "data")],
            refused: None,
            seen: std::sync::Mutex::default(),
        })
    };
    let converged = fake
        .converge_verifying(&resources, evaluator())
        .await?
        .map_err(|error| format!("nothing is known while planning: {error}"))?;
    let error = converged
        .applied
        .expect_err("a list is not a declared scalar");
    let InfrastructureError::ApplyIncomplete(incomplete) = &error else {
        return Err(format!("expected an incomplete apply, got {error}").into());
    };
    assert!(
        incomplete.failures[0]
            .error
            .to_string()
            .contains("fake_dyn.alpha.data is declared as a scalar"),
        "{error}"
    );
    assert!(fake.record("later").await.is_err(), "later must not start");

    let Err(error) = fake.converge_verifying(&resources, evaluator()).await? else {
        return Err("a recorded list must be refused while planning".into());
    };
    assert!(
        error.to_string().contains("declared as a scalar"),
        "{error}"
    );
    Ok(())
}

/// Replacing one resource and deleting another uses only outputs that have settled.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_real_output_verification_follows_replacement_and_deletion() -> TestResult {
    let fake = Fake::new().await?;
    let initial = json!({
        "kept": {"type": "fake_repl", "configuration": {"name": "first"}},
        "gone": {"type": "fake_plain", "configuration": {"name": "gone"}},
    });
    fake.converge(&initial, PlanMode::Apply).await?.applied?;
    let kept = declared_output("fake_repl", "kept", "id");
    let evaluator = Arc::new(RefusingVerification {
        declared: vec![kept.clone()],
        refused: None,
        seen: std::sync::Mutex::default(),
    });
    let changed = json!({"kept": {"type": "fake_repl", "configuration": {"name": "second"}}});
    let converged = fake
        .converge_verifying(&changed, Arc::clone(&evaluator))
        .await?
        .map_err(|error| error.to_string())?;
    converged.applied?;
    assert!(fake.record("gone").await.is_err(), "gone must be deleted");
    assert_eq!(fake.record("kept").await?.state["name"], "second");
    let seen = evaluator
        .seen
        .lock()
        .map_err(|_| "test verification poisoned")?;
    assert_eq!(seen.last(), Some(&vec![kept]), "{seen:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_sources_are_read_fresh_without_persisting_rows() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "outside"}}},
    });
    let mut engine = fake.engine_configuration(&configuration, &Cancellation::default())?;
    for expected_reads in 1..=2 {
        let plan = engine.plan(PlanMode::Apply).await?;
        assert!(plan.changes.is_empty());
        assert_eq!(
            fake.journal().matches("lookup: Read name=outside").count(),
            expected_reads
        );
        assert_eq!(
            fake.store.list(&fake.tenant).await?,
            [] as [cuenv_infrastructure::ManagedResource; 0]
        );
    }
    engine.shutdown().await;
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    assert!(fake.journal().matches("lookup: Read name=outside").count() >= 3);
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_references_observe_remote_changes() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "outside"}}},
        "resources": {"consumer": {"type": "fake_plain", "configuration": {
            "name": native_data_source("fake_lookup.lookup", "value"),
        }}},
    });
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    assert_eq!(
        fake.record("consumer").await?.state["name"],
        "lookup:outside"
    );
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);

    std::fs::write(fake.directory.path().join("lookup-value"), "remote-change")?;
    let changed = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    assert_eq!(
        actions(&changed.plan),
        [("fake_plain.consumer".to_string(), Action::Update)]
    );
    changed.applied?;
    assert_eq!(
        fake.record("consumer").await?.state["name"],
        "remote-change"
    );
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    let unchanged = fake.plan_configuration(&configuration).await?;
    assert_eq!(
        actions(&unchanged),
        [("fake_plain.consumer".to_string(), Action::NoOp)]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_resource_data_resource_chain_defers_reads_until_apply() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "resources": {
            "producer": {"type": "fake_plain", "configuration": {"name": "producer"}},
            "consumer": {"type": "fake_plain", "configuration": {
                "name": native_data_source("fake_lookup.lookup", "value"),
            }},
        },
        "data": {"lookup": {"type": "fake_lookup", "configuration": {
            "name": native_resource("fake_plain.producer", "id"),
        }}},
    });
    fake.plan_configuration(&configuration).await?;
    assert!(!fake.journal().contains("lookup: Read"));
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    assert_eq!(
        fake.record("consumer").await?.state["name"],
        "lookup:plain-1"
    );
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 2);
    let journal = fake.journal();
    let producer = journal
        .find("plain: Create name=producer")
        .ok_or("producer was not created")?;
    let lookup = journal
        .find("lookup: Read name=plain-1")
        .ok_or("lookup was not read")?;
    let consumer = journal
        .find("plain: Create name=lookup:plain-1")
        .ok_or("consumer was not created")?;
    assert!(producer < lookup && lookup < consumer, "{journal}");
    // Only managed prerequisites belong in persisted dependency edges.
    assert_eq!(
        fake.record("consumer").await?.dependencies,
        ["fake_plain.producer"]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_known_arguments_wait_for_changing_dependencies() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = |name: &str| {
        json!({
            "resources": {
                "producer": {"type": "fake_plain", "configuration": {"name": name}},
                "consumer": {"type": "fake_plain", "configuration": {
                    "name": native_data_source("fake_lookup.lookup", "value"),
                }},
            },
            "data": {"lookup": {"type": "fake_lookup", "dependsOn": ["producer"],
                "configuration": {"name": "known"}}},
        })
    };
    fake.converge_configuration(&configuration("before"), PlanMode::Apply)
        .await?
        .applied?;
    std::fs::write(fake.directory.path().join("lookup-value"), "after-change")?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    fake.plan_configuration(&configuration("after")).await?;
    assert!(
        !fake.journal().contains("lookup: Read"),
        "known arguments must still wait for a changing dependency"
    );
    fake.converge_configuration(&configuration("after"), PlanMode::Apply)
        .await?
        .applied?;
    let journal = fake.journal();
    let producer = journal
        .find("plain: Update name=after")
        .ok_or("producer was not updated")?;
    let lookup = journal
        .find("lookup: Read name=known")
        .ok_or("lookup was not read")?;
    let consumer = journal
        .find("plain: Update name=after-change")
        .ok_or("consumer was not updated")?;
    assert!(producer < lookup && lookup < consumer, "{journal}");
    assert_eq!(fake.record("consumer").await?.state["name"], "after-change");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_waits_through_an_unchanged_managed_prerequisite() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = |name: &str| {
        json!({
            "resources": {
                "ancestor": {"type": "fake_plain", "configuration": {"name": name}},
                "unchanged": {"type": "fake_plain", "dependsOn": ["ancestor"],
                    "configuration": {"name": "unchanged"}},
                "consumer": {"type": "fake_plain", "configuration": {
                    "name": native_data_source("fake_lookup.lookup", "value"),
                }},
            },
            "data": {"lookup": {"type": "fake_lookup", "dependsOn": ["unchanged"],
                "configuration": {"name": "known"}}},
        })
    };
    fake.converge_configuration(&configuration("before"), PlanMode::Apply)
        .await?
        .applied?;
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let plan = fake.plan_configuration(&configuration("after")).await?;
    assert_eq!(
        plan.changes
            .iter()
            .find(|change| change.address.name == "unchanged")
            .ok_or("unchanged prerequisite missing")?
            .action,
        Action::NoOp
    );
    assert!(
        !fake.journal().contains("lookup: Read"),
        "{}",
        fake.journal()
    );
    fake.converge_configuration(&configuration("after"), PlanMode::Apply)
        .await?
        .applied?;
    let journal = fake.journal();
    let changed = journal
        .find("plain: Update name=after")
        .ok_or("ancestor not updated")?;
    let read = journal
        .find("lookup: Read name=known")
        .ok_or("lookup not read")?;
    assert!(changed < read, "{journal}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_deferred_read_runs_without_a_consumer() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "resources": {"producer": {"type": "fake_plain", "configuration": {"name": "producer"}}},
        "data": {"unused": {"type": "fake_lookup", "dependsOn": ["producer"],
            "configuration": {"name": "unconsumed"}}},
    });
    let plan = fake.plan_configuration(&configuration).await?;
    assert!(!fake.journal().contains("lookup: Read"));
    assert_eq!(plan.changes.len(), 1);
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    let journal = fake.journal();
    let producer = journal
        .find("plain: Create name=producer")
        .ok_or("producer not created")?;
    let read = journal
        .find("lookup: Read name=unconsumed")
        .ok_or("unconsumed lookup not read")?;
    assert!(producer < read, "{journal}");
    assert_eq!(journal.matches("lookup: Read name=unconsumed").count(), 1);
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_managed_ancestry_survives_lookup_removal_for_destroy() -> TestResult {
    let fake = Fake::new().await?;
    std::fs::write(fake.directory.path().join("lookup-value"), "parent-a")?;
    let configuration = json!({
        "resources": {
            "parent": {"type": "fake_ordered", "configuration": {"name": "parent-a"}},
            "dependent": {"type": "fake_ordered", "configuration": {
                "name": "dependent-a",
                "parent_name": native_data_source("fake_lookup.lookup", "value"),
            }},
        },
        "data": {"lookup": {"type": "fake_lookup", "dependsOn": ["parent"],
            "configuration": {"name": "parent"}}},
    });
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    assert_eq!(
        fake.record("dependent").await?.dependencies,
        ["fake_ordered.parent"]
    );
    std::fs::write(fake.directory.path().join("journal.log"), "")?;
    let removed_lookup = json!({
        "data": {"unused": {"type": "fake_lookup", "configuration": {"name": "invalid"}}},
    });
    fake.converge_configuration(&removed_lookup, PlanMode::Destroy)
        .await?
        .applied?;
    let journal = fake.journal();
    assert!(!journal.contains("lookup: Read"), "{journal}");
    let dependent = journal
        .find("ordered: Delete name=dependent-a")
        .ok_or("dependent not deleted")?;
    let parent = journal
        .find("ordered: Delete name=parent-a")
        .ok_or("parent not deleted")?;
    assert!(dependent < parent, "{journal}");
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_destroy_does_not_start_an_unrelated_data_source_provider() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(
        &json!({"managed": {"type": "fake_plain", "configuration": {"name": "present"}}}),
        PlanMode::Apply,
    )
    .await?
    .applied?;
    let configuration = json!({
        "providers": {
            "fake": {"source": "example.com/test/fake", "path": fake.binary,
                "configuration": {"directory": fake.directory.path().to_string_lossy()}},
            "other": {"source": "example.com/test/other", "path": "/no-such-provider"},
        },
        "data": {"unused": {"type": "other_lookup", "configuration": {}}},
    });
    fake.converge_configuration(&configuration, PlanMode::Destroy)
        .await?
        .applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_completed_read_is_frozen_during_final_resource_replan() -> TestResult {
    let fake = Fake::new().await?;
    std::fs::write(fake.directory.path().join("lookup-value"), "dependent-a")?;
    let configuration = json!({
        "resources": {
            "parent": {"type": "fake_ordered", "configuration": {"name": "parent-a"}},
            "dependent": {"type": "fake_ordered", "configuration": {
                "name": native_data_source("fake_lookup.lookup", "value"),
                "parent_name": native_resource("fake_ordered.parent", "id"),
            }},
        },
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "outside"}}},
    });
    let mut engine = fake.engine_configuration(&configuration, &Cancellation::default())?;
    let lock = fake.store.lock(&fake.tenant, "frozen lookup").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    // Simulate remote data changing while the operator confirms the plan.
    std::fs::write(fake.directory.path().join("lookup-value"), "dependent-b")?;
    let applied = engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
        .await;
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    applied?;
    assert_eq!(fake.record("dependent").await?.state["name"], "dependent-a");
    assert_eq!(
        fake.journal().matches("lookup: Read name=outside").count(),
        1
    );
    let next = fake.plan_configuration(&configuration).await?;
    assert_eq!(
        next.changes
            .iter()
            .find(|change| change.address.name == "dependent")
            .ok_or("dependent missing from next plan")?
            .action,
        Action::Replace
    );
    assert_eq!(
        fake.journal().matches("lookup: Read name=outside").count(),
        2
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_failure_skips_only_dependents_and_redacts_returned_secrets() -> TestResult
{
    let fake = Fake::new().await?;
    fake.set_flag("lookup-error")?;
    let configuration = json!({
        "resources": {
            "producer": {"type": "fake_plain", "configuration": {"name": "producer"}},
            "consumer": {"type": "fake_plain", "configuration": {
                "name": native_data_source("fake_lookup.lookup", "value"),
            }},
            "unrelated": {"type": "fake_plain", "configuration": {"name": "unrelated"}},
        },
        "data": {"lookup": {"type": "fake_lookup", "dependsOn": ["producer"],
            "configuration": {"name": "known"}}},
    });
    let converged = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    let error = converged.applied.expect_err("lookup error must fail apply");
    assert!(error.to_string().contains("lookup failed"), "{error}");
    assert_eq!(skipped_addresses(&error), ["fake_plain.consumer"]);
    let secret = format!(
        "lookup-secret-{}",
        fake.directory
            .path()
            .file_name()
            .ok_or("no directory name")?
            .to_string_lossy()
    );
    assert!(!error.to_string().contains(&secret), "{error}");
    assert!(!cuenv_events::redact(&secret).contains(&secret));
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.address.name == "producer"));
    assert!(rows.iter().any(|row| row.address.name == "unrelated"));
    assert!(!fake.journal().contains("plain: Create name=lookup:"));
    Ok(())
}

/// Redaction must discover valid sensitive scalars even when a different field
/// makes the provider's entire result fail schema-directed decoding.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_malformed_result_redacts_sensitive_diagnostics() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("lookup-invalid-result")?;
    fake.set_flag("lookup-error")?;
    let secret = format!(
        "lookup-secret-{}",
        fake.directory
            .path()
            .file_name()
            .ok_or("no directory name")?
            .to_string_lossy()
    );
    // A unique fixture must not inherit registration from another test.
    assert_eq!(cuenv_events::redact(&secret), secret);
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "malformed"}}},
    });
    let error = fake
        .plan_configuration(&configuration)
        .await
        .expect_err("malformed provider state must fail planning");
    assert!(
        fake.journal()
            .contains("lookup: ReadDataSource returned invalid length with sensitive scalar")
    );
    let rendered = error.to_string();
    assert!(
        !rendered.contains(&secret),
        "malformed response leaked its sensitive value: {rendered}"
    );
    assert!(
        !cuenv_events::redact(&secret).contains(&secret),
        "valid sensitive scalar was not registered before rejecting malformed state"
    );
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

/// The lookup's value is public in its own schema; only the destination makes
/// it sensitive. Register that sensitivity before final ValidateResourceConfig.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_deferred_sensitive_destination_redacts_final_validation() -> TestResult {
    let fake = Fake::new().await?;
    let secret = format!("deferred-destination-secret-{}", uuid::Uuid::new_v4());
    std::fs::write(fake.directory.path().join("lookup-value"), &secret)?;
    fake.set_flag("fail-sensitive-validation")?;
    assert_eq!(cuenv_events::redact(&secret), secret);
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "dependsOn": ["producer"],
            "configuration": {"name": "public-result"}}},
        "resources": {
            "producer": {"type": "fake_plain", "configuration": {"name": "producer"}},
            "consumer": {"type": "fake_sensitive_input", "configuration": {
                "name": native_data_source("fake_lookup.lookup", "value"),
            }},
        },
    });
    let plan = fake.plan_configuration(&configuration).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.sensitive, ["name"]);
    assert!(!fake.journal().contains("lookup: Read"));
    let converged = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    let error = converged
        .applied
        .expect_err("known sensitive argument must fail final validation");
    let rendered = error.to_string();
    assert!(rendered.contains("sensitive input rejected"), "{rendered}");
    assert!(
        !rendered.contains(&secret),
        "final validation leaked the sensitive destination: {rendered}"
    );
    assert!(!cuenv_events::redact(&secret).contains(&secret));
    let journal = fake.journal();
    let producer = journal
        .find("plain: Create name=producer")
        .ok_or("producer not created")?;
    let lookup = journal
        .find("lookup: Read name=public-result")
        .ok_or("lookup not read")?;
    let validation = journal
        .find("sensitive_input: ValidateConfig rejected known name")
        .ok_or("known argument not validated")?;
    assert!(producer < lookup && lookup < validation, "{journal}");
    assert!(!journal.contains("sensitive_input: Create"));
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address.name, "producer");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_validation_happens_before_reading() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "invalid"}}},
    });
    let error = fake
        .plan_configuration(&configuration)
        .await
        .expect_err("provider must validate data configuration");
    assert!(error.to_string().contains("invalid lookup name"), "{error}");
    assert!(!fake.journal().contains("lookup: Read"));
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_data_source_sensitive_outputs_mask_resource_plans() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "private"}}},
        "resources": {"consumer": {"type": "fake_plain", "configuration": {
            "name": native_data_source("fake_lookup.lookup", "secret_value"),
        }}},
    });
    let plan = fake.plan_configuration(&configuration).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.sensitive, ["name"]);
    assert!(cuenv_infrastructure::render_plan(&plan).contains("+ name = (sensitive)"));
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    let record = fake.record("consumer").await?;
    let secret = record.state["name"].as_str().ok_or("missing secret")?;
    assert!(secret.starts_with("lookup-secret-"));
    assert!(!cuenv_events::redact(secret).contains(secret));
    assert!(!cuenv_infrastructure::render_plan(&plan).contains(secret));
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_attributes_and_blocks_with_computed_children_converge() -> TestResult {
    let fake = Fake::new().await?;
    let resources = |labels: &[&str]| {
        let rules: Vec<_> = labels.iter().map(|label| json!({"label": label})).collect();
        json!({"thing": {"type": "fake_nested", "configuration": {
            "name": "nested",
            "rules": rules,
            "rule": [{"label": "block"}],
        }}})
    };
    let created = fake.converge(&resources(&["a"]), PlanMode::Apply).await?;
    created.applied?;
    assert_eq!(created.plan.changes[0].action, Action::Create);
    let record = fake.record("thing").await?;
    assert_eq!(record.state["rules"][0]["rule_id"], "attribute-a");
    assert_eq!(record.state["rule"][0]["rule_id"], "block-block");

    // Computed children are carried from prior state: no perpetual diff.
    let plan = fake.plan(&resources(&["a"])).await?;
    assert!(!plan.has_changes(), "{:?}", actions(&plan));

    let updated = fake
        .converge(&resources(&["a", "b"]), PlanMode::Apply)
        .await?;
    updated.applied?;
    assert_eq!(updated.plan.changes[0].action, Action::Update);
    let record = fake.record("thing").await?;
    assert_eq!(record.state["rules"][1]["rule_id"], "attribute-b");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_import_refreshes_and_records_one_resource_without_applying() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "thing": {"type": "fake_plain", "configuration": {"name": "outside-id"}}
    });
    let mut engine = fake.engine(&resources, &Cancellation::default())?;
    let lock = fake.store.lock(&fake.tenant, "fake-import").await?;
    let address = cuenv_infrastructure::ResourceAddress::new("fake_plain", "thing");
    engine.import(&address, "outside-id", &lock).await?;
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state["id"], "outside-id");
    assert_eq!(rows[0].state["arn"], "arn:plain");
    let journal = fake.journal();
    assert!(journal.contains("ImportResourceState identifier=outside-id"));
    assert!(journal.contains("ReadResource imported private={}"));
    assert!(!journal.contains("plain: ApplyResourceChange"), "{journal}");

    let plan = engine.plan(PlanMode::Apply).await?;
    assert!(!plan.has_work(), "{:?}", actions(&plan));
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_import_rejects_unsupported_provider_responses_without_recording_state() -> TestResult
{
    for (response, expected) in [
        (json!({"resource_count": 0}), "returned 0 resources"),
        (json!({"resource_count": 2}), "returned 2 resources"),
        (json!({"type_name": "fake_repl"}), "different resource type"),
        (
            json!({"identity": true}),
            "without declaring an identity schema",
        ),
        (json!({"deferred": true}), "Invalid Deferred Response"),
    ] {
        let fake = Fake::new().await?;
        fake.set_import_response(&response)?;
        let resources = json!({
            "thing": {"type": "fake_plain", "configuration": {"name": "outside-id"}}
        });
        let error = fake
            .import(&resources, "outside-id")
            .await?
            .expect_err("unsupported import result must be refused");
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(
            fake.store.list(&fake.tenant).await?,
            [] as [cuenv_infrastructure::ManagedResource; 0]
        );
    }

    let fake = Fake::new().await?;
    fake.set_flag("import-refresh-null")?;
    let resources = json!({
        "thing": {"type": "fake_plain", "configuration": {"name": "outside-id"}}
    });
    let error = fake
        .import(&resources, "outside-id")
        .await?
        .expect_err("an object that disappears during refresh must not be recorded");
    assert!(
        error
            .to_string()
            .contains("found no existing object during refresh"),
        "{error}"
    );
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_import_refuses_an_occupied_address_before_calling_the_provider() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "thing": {"type": "fake_plain", "configuration": {"name": "outside-id"}}
    });
    fake.import(&resources, "outside-id").await??;

    let error = fake
        .import(&resources, "second-id")
        .await?
        .expect_err("an existing record must block import");
    assert!(error.to_string().contains("already records it"), "{error}");
    let journal = fake.journal();
    assert_eq!(
        journal.matches("ImportResourceState identifier=").count(),
        1
    );
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_output_references_infer_dependencies_and_stay_noop() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "primary": {"type": "fake_plain", "configuration": {"name": "zone"}},
        "record": {
            "type": "fake_repl",
            "configuration": {
                "name": native_resource("fake_plain.primary", "id"),
            },
        },
    });
    let created = fake.converge(&resources, PlanMode::Apply).await?;
    created.applied?;
    let record = fake.record("record").await?;
    assert_eq!(record.state["name"], "plain-1");
    assert_eq!(record.dependencies, ["fake_plain.primary"]);

    let unchanged = fake.plan(&resources).await?;
    assert!(!unchanged.has_work(), "{:?}", actions(&unchanged));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_output_references_fill_a_set_and_equal_members_merge() -> TestResult {
    let fake = Fake::new().await?;
    let mut resources = json!({
        "first": {"type": "fake_plain", "configuration": {"name": "first"}},
        "thing": {"type": "fake_tags", "configuration": {
            "tags": ["a", "a", native_resource("fake_plain.first", "id")],
        }},
    });
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    assert!(
        fake.journal().contains("tags: Create with 2 tags"),
        "{}",
        fake.journal()
    );
    let record = fake.record("thing").await?;
    assert_eq!(record.state["tags"], json!(["a", "plain-1"]));
    assert_eq!(record.dependencies, ["fake_plain.first"]);
    let unchanged = fake.plan(&resources).await?;
    assert!(!unchanged.has_work(), "{:?}", actions(&unchanged));

    // Every fake_plain has the same id, so the new member is unknown while
    // planning and equal to the existing one once known.
    resources["second"] = json!({"type": "fake_plain", "configuration": {"name": "second"}});
    resources["thing"]["configuration"]["tags"] = json!([
        native_resource("fake_plain.second", "id"),
        native_resource("fake_plain.first", "id"),
        "b",
    ]);
    let updated = fake.converge(&resources, PlanMode::Apply).await?;
    assert!(
        actions(&updated.plan).contains(&("fake_tags.thing".to_string(), Action::Update)),
        "{:?}",
        actions(&updated.plan)
    );
    updated.applied?;
    let record = fake.record("thing").await?;
    let mut tags: Vec<_> = record.state["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    tags.sort_unstable();
    assert_eq!(tags, ["b", "plain-1"]);
    let unchanged = fake.plan(&resources).await?;
    assert!(!unchanged.has_work(), "{:?}", actions(&unchanged));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_unknown_reference_keeps_the_provider_replacement_plan() -> TestResult {
    let fake = Fake::new().await?;
    let existing = json!({
        "record": {"type": "fake_repl", "configuration": {"name": "old"}}
    });
    fake.converge(&existing, PlanMode::Apply).await?.applied?;

    let desired = json!({
        "primary": {"type": "fake_plain", "configuration": {"name": "zone"}},
        "record": {
            "type": "fake_repl",
            "configuration": {
                "name": native_resource("fake_plain.primary", "id"),
            },
        },
    });
    let first = fake.converge(&desired, PlanMode::Apply).await?;
    assert_eq!(
        actions(&first.plan)
            .into_iter()
            .find(|(address, _)| address == "fake_repl.record")
            .map(|(_, action)| action),
        Some(Action::Replace),
        "{:?}",
        first.plan
    );
    first.applied?;
    assert_eq!(fake.record("record").await?.state["name"], "plain-1");
    assert!(fake.journal().contains("repl: Delete name=old"));

    let next = fake.plan(&desired).await?;
    assert!(!next.has_work(), "{:?}", actions(&next));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_referenced_create_ignores_requires_replace_without_prior_state() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("create-requires-replace")?;
    let desired = json!({
        "primary": {"type": "fake_plain", "configuration": {"name": "zone"}},
        "record": {
            "type": "fake_repl",
            "configuration": {
                "name": native_resource("fake_plain.primary", "id"),
            },
        },
    });
    let run = fake.converge(&desired, PlanMode::Apply).await?;
    run.applied?;
    assert_eq!(fake.record("record").await?.state["name"], "plain-1");
    Ok(())
}

fn nested_token_consumer(token: &serde_json::Value) -> serde_json::Value {
    json!({"type": "fake_token_consumer", "configuration": {
        "config": {"token": token, "label": "ordinary-sibling"},
    }})
}

fn nested_token_resources(source_name: &str) -> serde_json::Value {
    json!({
        "producer": {"type": "fake_token_source", "configuration": {"name": source_name}},
        "consumer": nested_token_consumer(&json!(native_resource("fake_token_source.producer", "token"))),
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_interrupt_during_final_cue_evaluation_releases_lock_and_discards_late_result()
-> TestResult {
    use cuenv_infrastructure::references::{
        ConfigurationEvaluator, ConfigurationSelector, ConfigurationSpecialization,
        NativeReference, SourceAddress, SpecializedConfiguration,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex};

    struct BlockingFinal {
        reference: NativeReference,
        entered: AtomicBool,
        finished: AtomicBool,
        gate: (Mutex<bool>, Condvar),
    }
    impl ConfigurationEvaluator for BlockingFinal {
        fn references(&self) -> &[NativeReference] {
            std::slice::from_ref(&self.reference)
        }
        fn declared_outputs(&self) -> &[cuenv_infrastructure::references::OutputIdentity] {
            &[]
        }
        fn declared_output_type(
            &self,
            _identity: &cuenv_infrastructure::references::OutputIdentity,
        ) -> Option<cuenv_manifest::manifest::InfrastructureOutputType> {
            None
        }
        fn verify(
            &self,
            _input: &cuenv_infrastructure::references::ConfigurationVerification<'_>,
        ) -> cuenv_infrastructure::Result<()> {
            Ok(())
        }
        fn specialize(
            &self,
            input: &ConfigurationSpecialization<'_>,
        ) -> cuenv_infrastructure::Result<SpecializedConfiguration> {
            if !input.sources.is_empty() {
                self.entered.store(true, Ordering::SeqCst);
                let released = self
                    .gate
                    .0
                    .lock()
                    .map_err(|_| InfrastructureError::configuration("test gate poisoned"))?;
                let _released = self
                    .gate
                    .1
                    .wait_while(released, |released| !*released)
                    .map_err(|_| InfrastructureError::configuration("test gate poisoned"))?;
                self.finished.store(true, Ordering::SeqCst);
            }
            let token = input
                .sources
                .values()
                .next()
                .map_or(serde_json::Value::Null, |value| value.to_display_json());
            Ok(SpecializedConfiguration {
                configuration: serde_json::Map::from_iter([(
                    "config".to_string(),
                    json!({"token": token, "label": "ordinary-sibling"}),
                )]),
                unresolved: input.deferred.to_vec(),
            })
        }
    }

    let fake = Fake::new().await?;
    let resources = nested_token_resources("interrupt");
    let cancellation = Cancellation::default();
    let evaluator = Arc::new(BlockingFinal {
        reference: NativeReference {
            consumer: SourceAddress::Resource(cuenv_infrastructure::ResourceAddress::new(
                "fake_token_consumer",
                "consumer",
            )),
            destination: vec![
                ConfigurationSelector::Field("config".into()),
                ConfigurationSelector::Field("token".into()),
            ],
            source: SourceAddress::Resource(cuenv_infrastructure::ResourceAddress::new(
                "fake_token_source",
                "producer",
            )),
            attribute: "token".into(),
            computed: false,
        },
        entered: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        gate: (Mutex::new(false), Condvar::new()),
    });
    let mut engine = fake.engine(&resources, &cancellation)?;
    engine.set_configuration_evaluator(evaluator.clone());
    let lock = fake
        .store
        .lock(&fake.tenant, "interrupt nested CUE evaluation")
        .await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    let store = Arc::clone(&fake.store);
    let tenant = fake.tenant.clone();
    let apply = tokio::spawn(async move {
        let result = engine
            .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
            .await;
        let unlocked = store.unlock(&tenant, &lock).await;
        engine.shutdown().await;
        unlocked?;
        result
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !evaluator.entered.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    cancellation.stop();
    let result = tokio::time::timeout(Duration::from_secs(5), apply).await??;
    assert!(matches!(
        result,
        Err(InfrastructureError::Interrupted { .. })
    ));
    let journal = fake.journal();
    assert!(journal.contains("token_source: Create"));
    assert!(!journal.contains("token_consumer: Create"));
    let next_lock = fake
        .store
        .lock(&fake.tenant, "lock released after interrupt")
        .await?;
    fake.store.unlock(&fake.tenant, &next_lock).await?;
    {
        let mut released = evaluator.gate.0.lock().map_err(|_| "test gate poisoned")?;
        *released = true;
        evaluator.gate.1.notify_all();
    }
    // The worker is pure: after it returns it cannot call the provider.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !evaluator.finished.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(!fake.journal().contains("token_consumer: Create"));
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_extreme_json_apply_result_is_recorded_before_future_send_is_refused() -> TestResult {
    for (flag, number) in [
        (None, "1e400"),
        (Some("json-number-underflow"), "1e-1000000000"),
    ] {
        for resource_type in ["fake_json_number", "fake_json_sensitive_number"] {
            for upgrade in [false, true] {
                let mut fake = Fake::new().await?;
                if let Some(flag) = flag {
                    fake.set_flag(flag)?;
                }
                let desired = json!({"number": {"type": resource_type, "configuration": {}}});
                let applied = fake.converge(&desired, PlanMode::Apply).await?;
                applied.applied?;
                assert!(fake.journal().contains("json_number: Create"));
                assert!(
                    fake.journal()
                        .contains("json_number: Apply returned extreme JSON number")
                );
                let record = fake.record("number").await?;
                assert_eq!(record.state["value"], number);
                if resource_type == "fake_json_sensitive_number" {
                    assert!(record.sensitive_attributes.contains(&"value".to_string()));
                }
                if upgrade {
                    fake.launch_as("terraform-provider-fake-v1")?;
                }
                // Reusing this value in another provider request must fail safely,
                // before even the raw JSON state-upgrade call is sent.
                assert!(fake.plan(&desired).await.is_err());
                assert!(!fake.journal().contains("json_number: UpgradeResourceState"));
                assert_eq!(fake.record("number").await?.state["value"], number);
            }
        }
    }
    Ok(())
}

/// Establish the fixture's normal single-nested-attribute behaviour without
/// references before relying on it to probe cuenv's reference implementation.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_literal_fixture_converges_and_replaces_at_ancestor() -> TestResult {
    let fake = Fake::new().await?;
    let initial = json!({
        "producer": {"type": "fake_token_source", "configuration": {"name": "baseline"}},
        "consumer": nested_token_consumer(&json!("ordinary-first-token")),
    });
    let source_plan = fake.plan(&initial).await?;
    let source = source_plan
        .changes
        .iter()
        .find(|change| change.address.name == "producer")
        .ok_or("source not planned")?;
    let cuenv_infrastructure::type_system::Value::Object(attributes) = &source.after else {
        return Err("source plan is not an object".into());
    };
    assert_eq!(
        attributes.get("token"),
        Some(&cuenv_infrastructure::type_system::Value::Unknown)
    );
    assert!(source.sensitive.contains(&"token".to_string()));
    fake.converge(&initial, PlanMode::Apply).await?.applied?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["config"]["label"], "ordinary-sibling");
    assert!(!fake.plan(&initial).await?.has_work());

    let desired = json!({
        "producer": initial["producer"],
        "consumer": nested_token_consumer(&json!("ordinary-second-token")),
    });
    let plan = fake.plan(&desired).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.action, Action::Replace);
    assert_eq!(consumer.requires_replace, ["config"]);
    fake.converge(&desired, PlanMode::Apply).await?.applied?;
    assert_eq!(
        fake.record("consumer").await?.state["config"]["token"],
        "ordinary-second-token"
    );
    Ok(())
}

/// An ordinary scalar source makes the exact nested unknown visible, separately
/// from the sensitive-source cases that intentionally mask the entire config.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_reference_renders_exact_unknown_leaf_before_apply() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "producer": {"type": "fake_plain", "configuration": {"name": "public-source"}},
        "consumer": nested_token_consumer(&json!(native_resource("fake_plain.producer", "id"))),
    });
    let plan = fake.plan(&resources).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert!(
        consumer.sensitive.is_empty(),
        "ordinary source unexpectedly masked config"
    );
    let displayed = consumer.after.to_display_json();
    assert_eq!(displayed["config"]["token"], "(known after apply)");
    assert_eq!(displayed["config"]["label"], "ordinary-sibling");
    let rendered = cuenv_infrastructure::render_plan(&plan);
    assert!(
        rendered.contains(r#"+ config = {label: "ordinary-sibling", token: (known after apply)}"#),
        "{rendered}"
    );

    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["config"]["token"], "plain-1");
    assert_eq!(consumer.dependencies, ["fake_plain.producer"]);
    assert!(!fake.plan(&resources).await?.has_work());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_reference_unknown_then_known_is_masked_ordered_and_noop() -> TestResult {
    let fake = Fake::new().await?;
    let resources = nested_token_resources("first");
    let plan = fake.plan(&resources).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.sensitive, ["config"]);
    let rendered = cuenv_infrastructure::render_plan(&plan);
    assert!(rendered.contains("+ config = (sensitive)"));
    assert!(rendered.contains("# config.token = (sensitive)"));

    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    let producer = fake.record("producer").await?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["config"]["token"], producer.state["token"]);
    assert_eq!(consumer.state["config"]["label"], "ordinary-sibling");
    assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
    assert_eq!(consumer.sensitive_attributes, ["config"]);
    let token = producer.state["token"]
        .as_str()
        .ok_or("producer token missing")?;
    assert!(!cuenv_events::redact(token).contains(token));
    let journal = fake.journal();
    assert!(
        !journal.contains(token),
        "fixture journal exposed the synthetic secret"
    );
    let source_created = journal
        .find("token_source: Create")
        .ok_or("source not created")?;
    let consumer_created = journal
        .find("token_consumer: Create")
        .ok_or("consumer not created")?;
    assert!(source_created < consumer_created);

    // Fake::plan launches a fresh engine: this also checks persisted sensitivity
    // and a known scalar source, rather than relying on apply's in-memory cache.
    let fresh = fake.plan(&resources).await?;
    assert!(!fresh.has_work(), "{:?}", actions(&fresh));
    assert!(!cuenv_infrastructure::render_plan(&fresh).contains(token));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_reference_preserves_unknown_ancestor_replacement() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&nested_token_resources("first"), PlanMode::Apply)
        .await?
        .applied?;
    fake.clear_journal()?;

    let desired = nested_token_resources("second");
    let plan = fake.plan(&desired).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.action, Action::Replace);
    assert_eq!(consumer.requires_replace, ["config"]);
    fake.converge(&desired, PlanMode::Apply).await?.applied?;
    let source = fake.record("producer").await?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["config"]["token"], source.state["token"]);
    assert_eq!(consumer.state["config"]["label"], "ordinary-sibling");
    let journal = fake.journal();
    let deleted = journal
        .find("token_consumer: Delete")
        .ok_or("consumer not deleted")?;
    let source_deleted = journal
        .find("token_source: Delete")
        .ok_or("source not deleted")?;
    let source_created = journal
        .find("token_source: Create")
        .ok_or("source not recreated")?;
    let recreated = journal
        .find("token_consumer: Create")
        .ok_or("consumer not recreated")?;
    assert!(
        deleted < source_deleted && source_deleted < source_created && source_created < recreated
    );
    assert!(!fake.plan(&desired).await?.has_work());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_final_plan_new_replacement_keeps_existing_consumer() -> TestResult {
    let fake = Fake::new().await?;
    let initial = json!({"consumer": nested_token_consumer(&json!("ordinary-existing-token"))});
    fake.converge(&initial, PlanMode::Apply).await?.applied?;
    let before = fake.record("consumer").await?;
    fake.clear_journal()?;
    fake.set_flag("token-consumer-late-replace")?;

    let run = fake
        .converge(&nested_token_resources("new"), PlanMode::Apply)
        .await?;
    let consumer = run
        .plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .ok_or("consumer not planned")?;
    assert_eq!(consumer.action, Action::Update);
    let error = run
        .applied
        .expect_err("a newly required replacement needs a fresh confirmed plan");
    assert!(
        error
            .to_string()
            .contains("replacement that was not in the confirmed plan")
    );
    let after = fake.record("consumer").await?;
    assert_eq!(
        before, after,
        "consumer record changed before replacement was confirmed"
    );
    let journal = fake.journal();
    assert!(journal.contains("token_consumer: Plan unknown token permits update"));
    assert!(journal.contains("token_consumer: Plan requires replacement at config"));
    assert!(!journal.contains("token_consumer: Delete"));
    assert!(!journal.contains("token_consumer: Update"));
    assert!(!journal.contains("token_consumer: Create"));
    assert_eq!(fake.record("producer").await?.state["name"], "new");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_reference_redacts_final_validation_failure() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("token-consumer-fail-validation")?;
    let run = fake
        .converge(&nested_token_resources("private"), PlanMode::Apply)
        .await?;
    let error = run
        .applied
        .expect_err("known token must fail final validation");
    let rendered = error.to_string();
    assert!(rendered.contains("rejected"));
    let producer = fake.record("producer").await?;
    let token = producer.state["token"]
        .as_str()
        .ok_or("producer token missing")?;
    assert!(
        !rendered.contains(token),
        "final validation exposed the synthetic secret"
    );
    assert!(!cuenv_events::redact(token).contains(token));
    let journal = fake.journal();
    assert!(journal.contains("token_consumer: ValidateConfig rejected known token"));
    assert!(!journal.contains("token_consumer: Create"));
    assert!(
        !journal.contains(token),
        "fixture journal exposed the synthetic secret"
    );
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_data_source_known_and_deferred_keep_managed_ancestry() -> TestResult {
    // Run separate fixtures so the known and deferred paths cannot borrow one
    // another's redaction registry entry or stored resource output.
    for configuration in [
        json!({
            "data": {"lookup": {"type": "fake_lookup", "configuration": {"name": "known"}}},
            "resources": {"consumer": nested_token_consumer(&json!(native_data_source("fake_lookup.lookup", "secret_value")))},
        }),
        json!({
            "data": {"lookup": {"type": "fake_lookup", "configuration": {
                "name": native_resource("fake_plain.producer", "id"),
            }}},
            "resources": {
                "producer": {"type": "fake_plain", "configuration": {"name": "public-source"}},
                "consumer": nested_token_consumer(&json!(native_data_source("fake_lookup.lookup", "secret_value"))),
            },
        }),
    ] {
        let fake = Fake::new().await?;
        let plan = fake.plan_configuration(&configuration).await?;
        let consumer = plan
            .changes
            .iter()
            .find(|change| change.address.name == "consumer")
            .ok_or("consumer not planned")?;
        assert_eq!(consumer.sensitive, ["config"]);
        let deferred = configuration["resources"].get("producer").is_some();
        assert_eq!(!fake.journal().contains("lookup: Read"), deferred);
        fake.clear_journal()?;
        fake.converge_configuration(&configuration, PlanMode::Apply)
            .await?
            .applied?;
        let consumer = fake.record("consumer").await?;
        let token = format!(
            "lookup-secret-{}",
            fake.directory
                .path()
                .file_name()
                .ok_or("fixture directory missing")?
                .to_string_lossy()
        );
        assert_eq!(consumer.state["config"]["token"], token);
        assert_eq!(consumer.state["config"]["label"], "ordinary-sibling");
        assert_eq!(consumer.sensitive_attributes, ["config"]);
        let expected_dependencies = if deferred {
            vec!["fake_plain.producer"]
        } else {
            Vec::new()
        };
        assert_eq!(consumer.dependencies, expected_dependencies);
        let journal = fake.journal();
        assert!(
            !journal.contains(&token),
            "fixture journal exposed the synthetic secret"
        );
        let lookup = journal.find("lookup: Read").ok_or("lookup not read")?;
        let created = journal
            .find("token_consumer: Create")
            .ok_or("consumer not created")?;
        assert!(lookup < created);
        if deferred {
            let producer = journal
                .find("plain: Create name=public-source")
                .ok_or("producer not created")?;
            assert!(producer < lookup);
        }
        assert_eq!(
            fake.store.list(&fake.tenant).await?.len(),
            if deferred { 2 } else { 1 }
        );
        assert!(!fake.plan_configuration(&configuration).await?.has_work());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_nested_token_data_source_destination_flows_to_nested_resource_destination()
-> TestResult {
    let fake = Fake::new().await?;
    let configuration = json!({
        "resources": {
            "producer": {"type": "fake_token_source", "configuration": {"name": "nested-data"}},
            "consumer": nested_token_consumer(&json!(native_data_source("fake_lookup.lookup", "nested_value"))),
        },
        "data": {"lookup": {"type": "fake_lookup", "configuration": {
            "name": "public-lookup-name",
            "config": {
                "token": native_resource("fake_token_source.producer", "token"),
                "label": "ordinary-data-sibling",
            },
        }}},
    });
    let plan = fake.plan_configuration(&configuration).await?;
    let lookup = plan
        .data_sources
        .iter()
        .find(|source| source.address.name == "lookup")
        .ok_or("lookup not planned")?;
    assert!(lookup.sensitive.contains(&"config".to_string()));
    assert!(!fake.journal().contains("lookup: Read"));
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    let producer = fake.record("producer").await?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["config"]["token"], producer.state["token"]);
    assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
    assert_eq!(consumer.state["config"]["label"], "ordinary-sibling");
    let token = producer.state["token"]
        .as_str()
        .ok_or("producer token missing")?;
    let journal = fake.journal();
    assert!(
        !journal.contains(token),
        "fixture journal exposed the synthetic secret"
    );
    let source = journal
        .find("token_source: Create")
        .ok_or("source not created")?;
    let lookup = journal
        .find("lookup: Read nested config")
        .ok_or("nested lookup not read")?;
    let consumer = journal
        .find("token_consumer: Create")
        .ok_or("consumer not created")?;
    assert!(source < lookup && lookup < consumer);
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 2);
    assert!(!fake.plan_configuration(&configuration).await?.has_work());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn referenced_replacement_orders_consumer_and_producer_in_one_apply() -> TestResult {
    let fake = Fake::new().await?;
    let reference = json!(native_resource("fake_obj.producer", "id"));
    let initial = json!({
        "producer": obj(&json!({"key": "old"})),
        "consumer": obj(&json!({
            "key": "child",
            "parent": reference,
            "version": reference,
        })),
    });
    fake.converge(&initial, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;

    let desired = json!({
        "producer": obj(&json!({"key": "new"})),
        "consumer": obj(&json!({
            "key": "child",
            "parent": reference,
            "version": reference,
        })),
    });
    let run = fake.converge(&desired, PlanMode::Apply).await?;
    let planned_actions = actions(&run.plan);
    assert_eq!(
        planned_actions
            .iter()
            .filter(|(_, action)| *action == Action::Replace)
            .count(),
        2,
        "{planned_actions:?}"
    );
    run.applied?;

    let changes = fake.changes();
    assert_eq!(changes.len(), 4, "{changes:?}");
    assert!(
        changes[0].starts_with("obj: Delete key=child"),
        "{changes:?}"
    );
    assert!(changes[1].starts_with("obj: Delete key=old"), "{changes:?}");
    assert!(changes[2].starts_with("obj: Create key=new"), "{changes:?}");
    assert!(
        changes[3].starts_with("obj: Create key=child parent=new"),
        "{changes:?}"
    );
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["parent"], "new");
    assert_eq!(consumer.state["version"], "new");
    assert_eq!(consumer.dependencies, ["fake_obj.producer"]);
    assert!(!fake.exists("old"));

    let unchanged = fake.plan(&desired).await?;
    assert!(!unchanged.has_work(), "{:?}", actions(&unchanged));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_sensitive_outputs_flow_through_references_masked_and_redacted() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({
        "secret": {"type": "fake_secret", "configuration": {"name": "private"}},
        "consumer": {
            "type": "fake_plain",
            "configuration": {
                "name": native_resource("fake_secret.secret", "arn"),
            },
        },
    });
    let plan = fake.plan(&resources).await?;
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "consumer")
        .expect("consumer is planned");
    assert_eq!(consumer.sensitive, ["name"]);
    assert!(
        cuenv_infrastructure::render_plan(&plan).contains("+ name = (sensitive)"),
        "{}",
        cuenv_infrastructure::render_plan(&plan)
    );

    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    let consumer = fake.record("consumer").await?;
    assert_eq!(consumer.state["name"], "arn:secret");
    assert!(!cuenv_events::redact("value arn:secret").contains("arn:secret"));

    let replanned = fake.plan(&resources).await?;
    assert!(!replanned.has_work(), "{:?}", actions(&replanned));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_json_planned_states_are_applied_as_planned() -> TestResult {
    let fake = Fake::new().await?;
    let resources =
        |name: &str| json!({"thing": {"type": "fake_jsonplan", "configuration": {"name": name}}});
    fake.converge(&resources("one"), PlanMode::Apply)
        .await?
        .applied?;
    let updated = fake.converge(&resources("two"), PlanMode::Apply).await?;
    updated.applied?;
    assert_eq!(updated.plan.changes[0].action, Action::Update);
    let journal = fake.journal();
    assert!(
        journal.contains("planned_state sent as JSON=true"),
        "{journal}"
    );
    assert!(
        !journal.contains("received planned_state null=true"),
        "{journal}"
    );
    assert_eq!(fake.record("thing").await?.state["name"], "two");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_semantically_equal_configuration_is_no_change() -> TestResult {
    let fake = Fake::new().await?;
    let resources =
        |name: &str| json!({"thing": {"type": "fake_semantic", "configuration": {"name": name}}});
    fake.converge(&resources("Hello"), PlanMode::Apply)
        .await?
        .applied?;
    let plan = fake.plan(&resources("HELLO")).await?;
    assert!(!plan.has_changes(), "{:?}", actions(&plan));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_taint_survives_a_failed_delete_of_its_replacement() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_taintdel", "configuration": {"name": "t"}}});

    // The create fails part way: the object is recorded, tainted.
    let failed = fake.converge(&resources, PlanMode::Apply).await?;
    assert!(failed.applied.is_err());
    assert!(fake.record("thing").await?.tainted);

    // Replacing it fails at the delete: it must stay tainted.
    fake.set_flag("create-ok")?;
    fake.set_flag("fail-delete")?;
    let failed = fake.converge(&resources, PlanMode::Apply).await?;
    assert_eq!(failed.plan.changes[0].action, Action::Replace);
    assert!(failed.applied.is_err());
    assert!(fake.record("thing").await?.tainted);

    fake.clear_flag("fail-delete")?;
    let replaced = fake.converge(&resources, PlanMode::Apply).await?;
    replaced.applied?;
    let record = fake.record("thing").await?;
    assert!(!record.tainted);
    assert_eq!(record.state["id"], "taintdel-1");
    Ok(())
}

/// Independent resources are applied side by side and their state is written
/// together; one that fails skips only what depends on it, and no marker of an
/// in-flight change is left behind.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_independent_creates_run_together_and_a_failure_skips_only_its_dependents()
-> TestResult {
    let fake = Fake::new().await?;
    let mut declared = serde_json::Map::new();
    for index in 0..8 {
        declared.insert(
            format!("obj{index}"),
            json!({"type": "fake_obj", "configuration": {"key": format!("key-{index}")}}),
        );
    }
    declared.insert(
        "bad".into(),
        json!({"type": "fake_taintdel", "configuration": {"name": "bad"}}),
    );
    declared.insert(
        "after".into(),
        json!({"type": "fake_obj", "dependsOn": ["bad"], "configuration": {"key": "after"}}),
    );
    let resources = serde_json::Value::Object(declared);

    let failed = fake.converge(&resources, PlanMode::Apply).await?;
    assert!(failed.applied.is_err());
    let rows = fake.store.list(&fake.tenant).await?;
    let names: Vec<&str> = rows
        .iter()
        .filter(|row| row.address.resource_type != "cuenv_inflight")
        .map(|row| row.address.name.as_str())
        .collect();
    for index in 0..8 {
        assert!(names.contains(&format!("obj{index}").as_str()), "{names:?}");
    }
    assert!(names.contains(&"bad"), "{names:?}");
    assert!(!names.contains(&"after"), "{names:?}");
    assert!(fake.record("bad").await?.tainted);
    assert!(
        rows.iter()
            .all(|row| row.address.resource_type != "cuenv_inflight"),
        "a change was left in flight: {rows:?}"
    );

    // What failed is replaced, and what waited for it follows.
    fake.set_flag("create-ok")?;
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    let rows = fake.store.list(&fake.tenant).await?;
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|row| !row.tainted));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_json_upgraded_states_are_read_not_dropped() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_plain", "configuration": {"name": "p"}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    fake.set_flag("upgrade-json")?;
    let plan = fake.plan(&resources).await?;
    assert!(!plan.has_changes(), "{:?}", actions(&plan));
    let journal = fake.journal();
    assert!(
        journal.contains("UpgradeResourceState sent as JSON=true"),
        "{journal}"
    );
    assert!(!journal.contains("current_state null=true"), "{journal}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_deletes_returning_the_object_are_errors_and_keep_it() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_undead", "configuration": {"name": "u"}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    let destroyed = fake.converge(&resources, PlanMode::Destroy).await?;
    let error = destroyed.applied.err().ok_or("destroy should fail")?;
    assert!(
        error
            .to_string()
            .contains("returned an object after deleting"),
        "{error}"
    );
    assert_eq!(fake.record("thing").await?.state["name"], "u");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_stop_ends_the_operation_in_flight_and_records_it() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_slow", "configuration": {"name": "s"}}});
    let cancellation = Cancellation::default();
    let mut engine = fake.engine(&resources, &cancellation)?;
    let lock = fake.store.lock(&fake.tenant, "fake").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    let started = std::time::Instant::now();
    let mut ignore_events = |_: cuenv_infrastructure::ApplyEvent| {};
    let (applied, ()) = tokio::join!(
        engine.apply(&plan, ApplyContext { lock: &lock }, &mut ignore_events),
        async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            cancellation.stop();
        }
    );
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(
        matches!(
            applied,
            Err(InfrastructureError::Interrupted {
                completed: 0,
                total: 1
            })
        ),
        "{applied:?}"
    );
    assert!(fake.journal().contains("slow: Create stopped"));
    // Whatever the stopped create returned is recorded, tainted.
    let record = fake.record("thing").await?;
    assert_eq!(record.state["id"], "partial");
    assert!(record.tainted);
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_terminate_kills_providers_at_once() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_slow", "configuration": {"name": "s"}}});
    let cancellation = Cancellation::default();
    let mut engine = fake.engine(&resources, &cancellation)?;
    let lock = fake.store.lock(&fake.tenant, "fake").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    assert_eq!(cancellation.live_provider_count(), 1);
    let started = std::time::Instant::now();
    let mut ignore_events = |_: cuenv_infrastructure::ApplyEvent| {};
    let (applied, ()) = tokio::join!(
        engine.apply(&plan, ApplyContext { lock: &lock }, &mut ignore_events),
        async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            cancellation.terminate_providers();
        }
    );
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(
        matches!(applied, Err(InfrastructureError::InterruptedUnknownOutcome { ref address, .. })
        if address == "fake_slow.thing"),
        "{applied:?}"
    );
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    assert_eq!(cancellation.live_provider_count(), 0);
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_providers_run_in_their_own_process_group() -> TestResult {
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
    let cancellation = Cancellation::default();
    let client = cuenv_infrastructure::plugin::ProviderClient::launch(
        &cuenv_infrastructure::plugin::LaunchOptions {
            binary: Path::new(&binary),
            withheld_environment_variables: &[],
            provider_environment_variables: &BTreeMap::new(),
            cancellation: &cancellation,
        },
    )
    .await?;
    let process = client
        .process_identifier()
        .ok_or("provider has no process")?;
    let stat = std::fs::read_to_string(format!("/proc/{process}/stat"))?;
    // Fields after the parenthesised command name: state, parent, group.
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .ok_or("malformed stat")?
        .1
        .split_whitespace()
        .collect();
    assert_eq!(fields.get(2).copied(), Some(process.to_string().as_str()));

    cancellation.terminate_providers();
    client.shutdown().await;
    assert!(!Path::new(&format!("/proc/{process}")).exists());
    Ok(())
}

/// A provider must not outlive cuenv, even one killed with `SIGKILL`: the
/// kernel kills it when the thread that launched it goes away.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
fn fake_providers_die_with_the_thread_that_launched_them() -> TestResult {
    let binary = environment_path("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?;
    let cancellation = Cancellation::default();
    let launcher = cancellation.clone();
    let process = std::thread::spawn(move || -> Result<u32, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(async {
            let client = cuenv_infrastructure::plugin::ProviderClient::launch(
                &cuenv_infrastructure::plugin::LaunchOptions {
                    binary: Path::new(&binary),
                    withheld_environment_variables: &[],
                    provider_environment_variables: &BTreeMap::new(),
                    cancellation: &launcher,
                },
            )
            .await
            .map_err(|error| error.to_string())?;
            let process = client.process_identifier().ok_or("no process")?;
            // Neither dropped nor shut down: only the kernel can end it.
            std::mem::forget(client);
            Ok(process)
        })
    })
    .join()
    .map_err(|_| "launcher thread panicked")??;
    let alive = || {
        std::fs::read_to_string(format!("/proc/{process}/stat")).is_ok_and(|stat| {
            !stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    cancellation.remove_socket_directories();
    assert!(!alive(), "provider {process} outlived its launcher");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_destroys_are_planned_and_can_be_refused() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_protect", "configuration": {"name": "p"}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;

    // The provider refuses the destroy plan: nothing is deleted, whether
    // destroying or dropping the resource from configuration.
    fake.set_flag("protect")?;
    for (resources, mode) in [
        (&resources, PlanMode::Destroy),
        (&json!({}), PlanMode::Apply),
    ] {
        let error = fake
            .converge(resources, mode)
            .await
            .err()
            .ok_or("a protected destroy must be refused")?;
        assert!(
            error.to_string().contains("deletion protection is enabled"),
            "{error}"
        );
    }
    assert!(!fake.journal().contains("protect: Delete"));
    assert_eq!(fake.record("thing").await?.state["name"], "p");

    // Allowed: the private data of the destroy plan reaches the delete.
    fake.clear_flag("protect")?;
    fake.converge(&resources, PlanMode::Destroy)
        .await?
        .applied?;
    let journal = fake.journal();
    assert!(
        journal.contains(r#"protect: Delete name=p private="planned""#),
        "{journal}"
    );
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_inconsistent_apply_results_are_errors_and_taint_creates() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_drift", "configuration": {"name": "d"}}});
    let created = fake.converge(&resources, PlanMode::Apply).await?;
    let error = created
        .applied
        .err()
        .ok_or("an inconsistent result must fail the apply")?
        .to_string();
    assert!(
        error.contains("inconsistent result after the create of fake_drift.thing"),
        "{error}"
    );
    assert!(error.contains("name: planned value changed"), "{error}");
    assert!(!error.contains("d-drifted"), "{error}");
    // What the provider returned is recorded, tainted, so it is replaced.
    let record = fake.record("thing").await?;
    assert!(record.tainted);
    assert_eq!(record.state["name"], "d-drifted");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_dynamic_values_keep_their_type() -> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_dyn", "configuration": {"name": "x"}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    // Sent back as the list it is, the value shows no difference.
    let plan = fake.plan(&resources).await?;
    assert!(!plan.has_changes(), "{:?}", actions(&plan));
    let record = fake.record("thing").await?;
    assert_eq!(record.state["data"]["type"], json!(["list", "string"]));
    let journal = fake.journal();
    assert!(
        journal.contains("received data of type basetypes.ListValue"),
        "{journal}"
    );
    assert!(!journal.contains("TupleValue"), "{journal}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_state_from_a_newer_schema_version_is_refused() -> TestResult {
    let mut fake = Fake::new().await?;
    let resources = json!({"thing": {"type": "fake_version", "configuration": {"name": "v"}}});
    fake.launch_as("terraform-provider-fake-v1")?;
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    assert_eq!(fake.record("thing").await?.schema_version, 1);

    // An older provider must not be handed (and silently downgrade) it.
    fake.launch_default()?;
    let error = fake
        .plan(&resources)
        .await
        .err()
        .ok_or("state from a newer schema must be refused")?
        .to_string();
    assert!(error.contains("resource schema version 1"), "{error}");
    assert!(error.contains("only knows version 0"), "{error}");
    assert!(
        !fake.journal().contains("version: UpgradeResourceState"),
        "the provider was called"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_set_configuration_holds_each_value_once() -> TestResult {
    let fake = Fake::new().await?;
    let resources =
        json!({"thing": {"type": "fake_tags", "configuration": {"tags": ["a", "b", "a"]}}});
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    assert!(fake.journal().contains("tags: Create with 2 tags"));
    let plan = fake.plan(&resources).await?;
    assert!(!plan.has_changes(), "{:?}", actions(&plan));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_stop_between_the_halves_of_a_replacement_skips_the_create() -> TestResult {
    let fake = Fake::new().await?;
    let resources =
        |name: &str| json!({"thing": {"type": "fake_repl", "configuration": {"name": name}}});
    fake.converge(&resources("a"), PlanMode::Apply)
        .await?
        .applied?;
    fake.set_flag("slow-delete")?;

    let cancellation = Cancellation::default();
    let mut engine = fake.engine(&resources("b"), &cancellation)?;
    let lock = fake.store.lock(&fake.tenant, "fake").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    assert_eq!(plan.changes[0].action, Action::Replace);
    let mut events = Vec::new();
    let mut collect = |event| events.push(event);
    let (applied, ()) = tokio::join!(
        engine.apply(&plan, ApplyContext { lock: &lock }, &mut collect),
        async {
            // Stop while the delete half is running.
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancellation.stop();
        }
    );
    assert!(
        matches!(
            applied,
            Err(InfrastructureError::Interrupted {
                completed: 0,
                total: 1
            })
        ),
        "{applied:?}"
    );
    let journal = fake.journal();
    assert!(
        journal.contains("repl: Delete name=a finished"),
        "{journal}"
    );
    assert!(!journal.contains("repl: Create name=b"), "{journal}");
    assert_eq!(uncreated_addresses(&events), ["fake_repl.thing"]);
    // The delete is recorded; the next apply creates the replacement.
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Apply order and failure semantics (fake_obj: real objects as files)
// ---------------------------------------------------------------------------

// The helpers between these markers use the error and event types that
// report incomplete applies.
// BEGIN INCOMPLETE APPLY API
fn failed_addresses(error: &InfrastructureError) -> Vec<String> {
    match error {
        InfrastructureError::ApplyIncomplete(incomplete) => incomplete
            .failures
            .iter()
            .map(|failure| failure.address.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn skipped_addresses(error: &InfrastructureError) -> Vec<String> {
    match error {
        InfrastructureError::ApplyIncomplete(incomplete) => {
            incomplete.skipped.iter().map(ToString::to_string).collect()
        }
        _ => Vec::new(),
    }
}

fn uncreated_in_error(error: &InfrastructureError) -> Vec<String> {
    match error {
        InfrastructureError::ApplyIncomplete(incomplete) => incomplete
            .deleted_not_recreated
            .iter()
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn uncreated_addresses(events: &[ApplyEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            ApplyEvent::DeletedNotRecreated { address } => Some(address.to_string()),
            _ => None,
        })
        .collect()
}
// END INCOMPLETE APPLY API

fn obj(configuration: &serde_json::Value) -> serde_json::Value {
    json!({"type": "fake_obj", "configuration": configuration})
}

fn obj_after(parent: &str, configuration: &serde_json::Value) -> serde_json::Value {
    json!({"type": "fake_obj", "dependsOn": [parent], "configuration": configuration})
}

impl Fake {
    /// The journal lines of the fake_obj operations that changed something.
    fn changes(&self) -> Vec<String> {
        self.journal()
            .lines()
            .filter(|line| {
                ["obj: Create", "obj: Update", "obj: Delete"]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            })
            .map(str::to_string)
            .collect()
    }

    fn clear_journal(&self) -> TestResult {
        std::fs::write(self.directory.path().join("journal.log"), "")?;
        Ok(())
    }

    /// Whether the fake_obj object `key` exists.
    fn exists(&self, key: &str) -> bool {
        self.directory.path().join(format!("obj-{key}")).exists()
    }

    async fn addresses(&self) -> TestResult<Vec<String>> {
        Ok(self
            .store
            .list(&self.tenant)
            .await?
            .into_iter()
            .map(|row| row.address.to_string())
            .collect())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_an_unrelated_failure_does_not_leave_a_replacement_destroyed() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "aaa": obj(&json!({"key": "aaa", "mode": "x"})),
        "zzz": obj(&json!({"key": "zzz", "version": "1"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    fake.set_flag("fail-update-aaa")?;
    let second = json!({
        "aaa": obj(&json!({"key": "aaa", "mode": "y"})),
        "zzz": obj(&json!({"key": "zzz", "version": "2"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let error = run.applied.expect_err("aaa's update fails");
    // zzz does not depend on aaa: it was replaced and recreated.
    assert!(fake.exists("zzz"), "zzz was destroyed and not recreated");
    assert_eq!(fake.record("zzz").await?.state["version"], "2");
    assert_eq!(fake.record("aaa").await?.state["mode"], "x");
    assert_eq!(failed_addresses(&error), ["fake_obj.aaa"]);
    assert_eq!(uncreated_in_error(&error), [] as [String; 0]);
    assert_eq!(uncreated_addresses(&run.events), [] as [String; 0]);

    fake.clear_flag("fail-update-aaa")?;
    fake.converge(&second, PlanMode::Apply).await?.applied?;
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_failing_create_does_not_strand_another_replacement() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "aaa": obj(&json!({"key": "aaa", "version": "1"})),
        "zzz": obj(&json!({"key": "zzz", "version": "1"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    fake.set_flag("fail-create-aaa")?;
    let second = json!({
        "aaa": obj(&json!({"key": "aaa", "version": "2"})),
        "zzz": obj(&json!({"key": "zzz", "version": "2"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let error = run.applied.expect_err("aaa's create fails");
    // zzz was replaced in full; aaa is reported as deleted but not recreated.
    assert!(fake.exists("zzz"), "zzz was destroyed and not recreated");
    assert_eq!(fake.record("zzz").await?.state["version"], "2");
    assert!(!fake.exists("aaa"));
    assert_eq!(failed_addresses(&error), ["fake_obj.aaa"]);
    assert_eq!(uncreated_in_error(&error), ["fake_obj.aaa"]);
    assert_eq!(uncreated_addresses(&run.events), ["fake_obj.aaa"]);

    // The next apply creates what is missing.
    fake.clear_flag("fail-create-aaa")?;
    fake.converge(&second, PlanMode::Apply).await?.applied?;
    assert!(fake.exists("aaa"));
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_replacement_whose_new_prerequisite_fails_to_create_is_left_deleted() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(
        &json!({"r": obj(&json!({"key": "R", "version": "1"}))}),
        PlanMode::Apply,
    )
    .await?
    .applied?;
    fake.clear_journal()?;
    fake.set_flag("fail-create-P2")?;
    let second = json!({
        "p2": obj(&json!({"key": "P2"})),
        "r": obj_after("p2", &json!({"key": "R", "version": "2", "parent": "P2"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let error = run.applied.expect_err("p2's create fails");
    // The old object of R goes before the create of its new prerequisite P2,
    // which failed: R is deleted and not recreated, loudly.
    assert!(!fake.exists("R"), "R was not deleted before P2's create");
    assert!(!fake.exists("P2"));
    assert_eq!(failed_addresses(&error), ["fake_obj.p2"]);
    assert_eq!(skipped_addresses(&error), [] as [String; 0]);
    assert_eq!(uncreated_in_error(&error), ["fake_obj.r"]);
    assert_eq!(uncreated_addresses(&run.events), ["fake_obj.r"]);
    assert_eq!(fake.addresses().await?, [] as [String; 0]);

    // The next successful apply creates what is missing.
    fake.clear_flag("fail-create-P2")?;
    fake.converge(&second, PlanMode::Apply).await?.applied?;
    assert_eq!(fake.record("r").await?.state["version"], "2");
    assert!(fake.exists("R") && fake.exists("P2"));
    assert!(
        !fake
            .converge(&second, PlanMode::Apply)
            .await?
            .plan
            .has_work()
    );
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_renaming_a_key_with_the_same_identity_deletes_the_old_object_first() -> TestResult {
    let fake = Fake::new().await?;
    fake.converge(&json!({"old": obj(&json!({"key": "K"}))}), PlanMode::Apply)
        .await?
        .applied?;
    fake.clear_journal()?;
    let renamed = json!({"new": obj(&json!({"key": "K"}))});
    let run = fake.converge(&renamed, PlanMode::Apply).await?;
    // The preview is the order of events: the orphan goes first.
    assert_eq!(
        actions(&run.plan),
        vec![
            ("fake_obj.old".to_string(), Action::Delete),
            ("fake_obj.new".to_string(), Action::Create),
        ]
    );
    run.applied?;
    let changes = fake.changes();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes[0].starts_with("obj: Delete key=K"), "{changes:?}");
    assert!(changes[1].starts_with("obj: Create key=K"), "{changes:?}");
    assert!(fake.exists("K"));
    assert_eq!(fake.addresses().await?, ["fake_obj.new"]);
    assert!(
        !fake
            .converge(&renamed, PlanMode::Apply)
            .await?
            .plan
            .has_work()
    );
    fake.converge(&renamed, PlanMode::Destroy).await?.applied?;
    assert!(!fake.exists("K"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_removed_child_is_deleted_before_its_parent_is_updated() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "p": obj(&json!({"key": "P"})),
        "c": obj_after("p", &json!({"key": "C", "parent": "P"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    // The update to "solo" needs a parent without children.
    let second = json!({"p": obj(&json!({"key": "P", "mode": "solo"}))});
    let run = fake.converge(&second, PlanMode::Apply).await?;
    assert_eq!(
        actions(&run.plan),
        vec![
            ("fake_obj.c".to_string(), Action::Delete),
            ("fake_obj.p".to_string(), Action::Update),
        ]
    );
    run.applied?;
    let changes = fake.changes();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes[0].starts_with("obj: Delete key=C"), "{changes:?}");
    assert!(changes[1].starts_with("obj: Update key=P"), "{changes:?}");
    assert_eq!(fake.addresses().await?, ["fake_obj.p"]);
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_vanished_object_is_recreated_under_the_same_generation() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({"a": obj(&json!({"key": "A"}))});
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    let before = fake.record("a").await?;
    std::fs::remove_file(fake.directory.path().join("obj-A"))?;
    let run = fake.converge(&first, PlanMode::Apply).await?;
    assert_eq!(
        actions(&run.plan),
        vec![("fake_obj.a".to_string(), Action::Create)]
    );
    run.applied?;
    let recreated = fake.record("a").await?;
    // The record is the same insertion, rewritten once more.
    assert_eq!(recreated.generation, before.generation);
    assert_eq!(recreated.serial, before.serial + 1);
    // A replacement removes the record and inserts a new one.
    let second = json!({"a": obj(&json!({"key": "A", "version": "2"}))});
    fake.converge(&second, PlanMode::Apply).await?.applied?;
    assert_ne!(fake.record("a").await?.generation, before.generation);
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_replacement_delete_is_sent_the_changes_private_data() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "p": obj(&json!({"key": "P", "version": "1"})),
        "c": obj_after("p", &json!({"key": "C", "parent": "P"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    // `p` is replaced and its dependent `c` removed.
    let second = json!({"p": obj(&json!({"key": "P", "version": "2"}))});
    let run = fake.converge(&second, PlanMode::Apply).await?;
    assert_eq!(
        actions(&run.plan),
        vec![
            ("fake_obj.c".to_string(), Action::Delete),
            ("fake_obj.p".to_string(), Action::Replace),
        ]
    );
    run.applied?;
    assert_eq!(
        fake.changes(),
        vec![
            // A plain delete is sent its destroy plan's private data.
            r#"obj: Delete key=C private="planned-destroy-C""#.to_string(),
            // The delete half of a replacement is sent the private data of
            // the change, which is the create plan's (version 2), not the
            // data refreshed from the old object (version 1).
            r#"obj: Delete key=P private="planned-create-P-v2""#.to_string(),
            "obj: Create key=P parent=".to_string(),
        ]
    );
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_type_change_does_not_create_a_false_dependency_cycle() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "x": obj_after("y", &json!({"key": "X"})),
        "y": obj(&json!({"key": "Y"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    // A child of X blocks its deletion once.
    std::fs::write(
        fake.directory.path().join("obj-blocker"),
        br#"{"parent":"X","mode":""}"#,
    )?;
    // `x` becomes another type (a new address; the old record is an orphan)
    // and `y` now depends on the new `x`.
    let second = json!({
        "x": {"type": "fake_obj2", "configuration": {"key": "X2"}},
        "y": {"type": "fake_obj", "dependsOn": ["x"], "configuration": {"key": "Y"}},
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let error = run.applied.expect_err("the old x cannot be deleted yet");
    assert_eq!(failed_addresses(&error), ["fake_obj.x"]);
    // Dependencies are stored as full addresses, so the two records named x
    // stay distinct.
    assert_eq!(fake.record("y").await?.dependencies, ["fake_obj2.x"]);
    std::fs::remove_file(fake.directory.path().join("obj-blocker"))?;
    // With bare names this destroy saw a cycle between "x" and "y".
    fake.converge(&json!({}), PlanMode::Destroy)
        .await?
        .applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(!fake.exists("X") && !fake.exists("X2") && !fake.exists("Y"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_dependency_cycle_in_state_does_not_wedge_destroy() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "a": obj(&json!({"key": "A"})),
        "b": obj(&json!({"key": "B"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    // Damage the stored dependencies so that each depends on the other.
    let lock = fake.store.lock(&fake.tenant, "damage").await?;
    for (name, dependency) in [("a", "fake_obj.b"), ("b", "fake_obj.a")] {
        let mut row = fake.record(name).await?;
        row.dependencies = vec![dependency.to_string()];
        fake.store.put(&fake.tenant, &lock, &row).await?;
    }
    fake.store.unlock(&fake.tenant, &lock).await?;
    fake.clear_journal()?;

    // Stored dependencies are history: the cycle is reported as a warning,
    // not refused, so the project can still be destroyed.
    let plan = fake.plan(&json!({})).await?;
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("cycle")),
        "{:?}",
        plan.warnings
    );
    let run = fake.converge(&json!({}), PlanMode::Destroy).await?;
    run.applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(!fake.exists("A") && !fake.exists("B"));
    Ok(())
}

/// The scenario of the rename tests: `old` becomes `new` (the same real
/// object, key K) and `r`, which depended on `old`, follows. `after` is the
/// configuration `r` has once renamed.
async fn rename_with_a_dependent(after: serde_json::Value) -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "old": obj(&json!({"key": "K"})),
        "r": obj_after("old", &json!({"key": "R", "version": "1"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    let renamed = json!({
        "new": obj(&json!({"key": "K"})),
        "r": obj_after("new", &after),
    });
    let run = fake.converge(&renamed, PlanMode::Apply).await?;
    let plan = actions(&run.plan);
    run.applied
        .map_err(|error| format!("{error}; plan {plan:?}; journal {:?}", fake.changes()))?;
    // The old object is deleted before the new one takes its identity.
    let changes = fake.changes();
    let position = |prefix: &str| changes.iter().position(|line| line.starts_with(prefix));
    let deleted = position("obj: Delete key=K").ok_or("K was never deleted")?;
    let created = position("obj: Create key=K").ok_or("K was never created")?;
    assert!(deleted < created, "{changes:?}");
    assert!(fake.exists("K"), "the object both resources name is gone");
    assert_eq!(fake.addresses().await?, ["fake_obj.new", "fake_obj.r"]);
    assert_eq!(fake.record("r").await?.dependencies, ["fake_obj.new"]);
    assert!(
        !fake
            .converge(&renamed, PlanMode::Apply)
            .await?
            .plan
            .has_work()
    );
    fake.converge(&renamed, PlanMode::Destroy).await?.applied?;
    assert!(!fake.exists("K") && !fake.exists("R"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_renaming_a_resource_whose_dependent_only_follows_deletes_the_old_one_first()
-> TestResult {
    rename_with_a_dependent(json!({"key": "R", "version": "1"})).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_renaming_a_resource_whose_dependent_is_updated_deletes_the_old_one_first()
-> TestResult {
    rename_with_a_dependent(json!({"key": "R", "version": "1", "mode": "m"})).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_renaming_a_resource_whose_dependent_is_replaced_deletes_the_old_one_first()
-> TestResult {
    rename_with_a_dependent(json!({"key": "R", "version": "2"})).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_type_change_with_a_dependent_deletes_the_old_object_first() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "x": obj(&json!({"key": "X"})),
        "y": obj_after("x", &json!({"key": "Y"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.clear_journal()?;
    // `x` keeps its key but becomes another type: a new address, and the old
    // one an orphan, over the same real object.
    let second = json!({
        "x": {"type": "fake_obj2", "configuration": {"key": "X"}},
        "y": obj_after("x", &json!({"key": "Y"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let plan = actions(&run.plan);
    run.applied
        .map_err(|error| format!("{error}; plan {plan:?}; journal {:?}", fake.changes()))?;
    let changes = fake.changes();
    assert!(changes[0].starts_with("obj: Delete key=X"), "{changes:?}");
    assert!(changes[1].starts_with("obj: Create key=X"), "{changes:?}");
    assert!(fake.exists("X"));
    assert_eq!(fake.addresses().await?, ["fake_obj.y", "fake_obj2.x"]);
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_partial_failure_leaves_no_dependency_cycle_that_wedges_destroy() -> TestResult {
    let fake = Fake::new().await?;
    let first = json!({
        "x": obj_after("y", &json!({"key": "X"})),
        "y": obj(&json!({"key": "Y"})),
        "z": obj(&json!({"key": "Z"})),
    });
    fake.converge(&first, PlanMode::Apply).await?.applied?;
    fake.set_flag("fail-update-Z")?;
    // x now depends on z and y on x: swapping y and z around x. z's update
    // fails, so x cannot be rewritten, so y must not be either.
    let second = json!({
        "x": obj_after("z", &json!({"key": "X"})),
        "y": obj_after("x", &json!({"key": "Y", "mode": "m"})),
        "z": obj(&json!({"key": "Z", "mode": "m"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let error = run.applied.expect_err("z's update fails");
    assert_eq!(failed_addresses(&error), ["fake_obj.z"]);
    let mut skipped = skipped_addresses(&error);
    skipped.sort();
    assert_eq!(skipped, ["fake_obj.x", "fake_obj.y"]);
    assert_eq!(fake.record("x").await?.dependencies, ["fake_obj.y"]);
    assert_eq!(fake.record("y").await?.dependencies, [] as [String; 0]);

    // The project can still be destroyed.
    fake.converge(&json!({}), PlanMode::Destroy)
        .await?
        .applied?;
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_stopped_replacement_waits_only_for_its_own_prerequisites() -> TestResult {
    let fake = Fake::new().await?;
    let versions = |version: &str, mode: &str| {
        json!({
            "p": obj(&json!({"key": "P", "mode": mode})),
            "x": obj_after("p", &json!({"key": "X", "version": version})),
            "y": obj(&json!({"key": "Y", "version": version})),
        })
    };
    fake.converge(&versions("1", ""), PlanMode::Apply)
        .await?
        .applied?;
    fake.clear_journal()?;
    // x and y are replaced and p updated. x's create needs p's update, which
    // needs x's delete. After x's delete the run stops at the next change:
    // that must be p's update (x's prerequisite), not y's unrelated delete.
    let cancellation = Cancellation::default();
    let mut engine = fake.engine(&versions("2", "m"), &cancellation)?;
    let lock = fake.store.lock(&fake.tenant, "fake").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    let mut events = Vec::new();
    let mut started = 0;
    let stopper = cancellation.clone();
    let applied = engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |event| {
            if matches!(event, ApplyEvent::Started { .. }) {
                started += 1;
                if started == 2 {
                    stopper.stop();
                }
            }
            events.push(event);
        })
        .await;
    assert!(
        matches!(applied, Err(InfrastructureError::Interrupted { .. })),
        "{applied:?}"
    );
    let changes = fake.changes();
    assert!(
        changes.iter().all(|line| !line.contains("key=Y")),
        "y was touched before x's prerequisite: {changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|line| line.starts_with("obj: Update key=P")),
        "{changes:?}"
    );
    assert_eq!(uncreated_addresses(&events), ["fake_obj.x"]);
    fake.store.unlock(&fake.tenant, &lock).await?;
    engine.shutdown().await;
    // The next apply finishes the job.
    fake.converge(&versions("2", "m"), PlanMode::Apply)
        .await?
        .applied?;
    assert!(fake.exists("X") && fake.exists("Y"));
    fake.converge(&versions("2", "m"), PlanMode::Destroy)
        .await?
        .applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_lost_lock_stops_a_replacement_before_the_provider_acts() -> TestResult {
    let fake = Fake::new().await?;
    let versions = |version: &str| json!({"x": obj(&json!({"key": "X", "version": version}))});
    fake.converge(&versions("1"), PlanMode::Apply)
        .await?
        .applied?;
    fake.clear_journal()?;
    // The lock is lost as the delete starts. The in-flight marker is written
    // under the lock before the provider is called, so that write fails and
    // the provider never acts: nothing is deleted or left unrecorded.
    let mut engine = fake.engine(&versions("2"), &Cancellation::default())?;
    let lock = fake.store.lock(&fake.tenant, "fake").await?;
    let plan = engine.plan(PlanMode::Apply).await?;
    let mut events = Vec::new();
    let store = Arc::clone(&fake.store);
    let tenant = fake.tenant.clone();
    let applied = engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |event| {
            if matches!(event, ApplyEvent::Started { .. }) {
                let store = Arc::clone(&store);
                let tenant = tenant.clone();
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async move {
                        if let Ok(Some(current)) = store.current_lock(&tenant).await
                            && let Some(identifier) = current.identifier()
                        {
                            let _ = store.force_unlock(&tenant, identifier).await;
                        }
                    });
                });
            }
            events.push(event);
        })
        .await;
    engine.shutdown().await;
    assert!(applied.is_err(), "{applied:?}");
    assert!(
        fake.exists("X"),
        "the provider must not act without the lock"
    );
    assert!(uncreated_addresses(&events).is_empty(), "{events:?}");
    assert!(
        !fake.journal().contains("ApplyResourceChange"),
        "{}",
        fake.journal()
    );
    assert!(
        fake.store
            .list(&fake.tenant)
            .await?
            .iter()
            .all(|record| record.address.resource_type != "cuenv_inflight"),
        "no marker was written without the lock"
    );
    // The next apply replaces it.
    fake.converge(&versions("2"), PlanMode::Apply)
        .await?
        .applied?;
    assert!(fake.exists("X"));
    fake.converge(&versions("2"), PlanMode::Destroy)
        .await?
        .applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_a_tainted_replacement_plans_its_create_with_the_old_objects_private_data()
-> TestResult {
    let fake = Fake::new().await?;
    let resources = json!({"t": obj(&json!({"key": "T", "version": "1"}))});
    fake.set_flag("taint-create-T")?;
    let failed = fake.converge(&resources, PlanMode::Apply).await?;
    assert!(failed.applied.is_err());
    let tainted = fake.record("t").await?;
    assert!(tainted.tainted);
    assert!(
        !tainted.private.is_empty(),
        "the record holds no private data"
    );
    fake.clear_flag("taint-create-T")?;
    fake.clear_journal()?;
    let replaced = fake.converge(&resources, PlanMode::Apply).await?;
    assert_eq!(replaced.plan.changes[0].action, Action::Replace);
    replaced.applied?;
    // Terraform hands the create plan the private data of the object it
    // replaces.
    let journal = fake.journal();
    assert!(
        journal.contains(r#"obj: PlanCreate key=T priorPrivate="created-T""#),
        "{journal}"
    );
    fake.converge(&resources, PlanMode::Destroy)
        .await?
        .applied?;
    Ok(())
}

/// The state and the project directory a run with the local provider acts on.
struct LocalProject<'project> {
    store: &'project Arc<dyn StateStore>,
    tenant: &'project TenantKey,
    directory: &'project Path,
}

/// Plan and apply `resources` with the local provider.
async fn local_converge(
    local: &LocalProject<'_>,
    resources: serde_json::Value,
    mode: PlanMode,
) -> TestResult<Converged> {
    let LocalProject {
        store,
        tenant,
        directory: project,
    } = local;
    let infrastructure: Infrastructure = serde_json::from_value(json!({
        "state": {"turso": {"url": "http://unused"}},
        "providers": {"local": {
            "source": "hashicorp/local",
            "path": environment_path("CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER")?,
        }},
        "resources": resources,
    }))?;
    let mut engine = InfrastructureEngine::new(EngineSetup {
        tenant: (*tenant).clone(),
        store: Arc::clone(store),
        infrastructure,
        options: engine_options(project, &Cancellation::default()),
    });
    let lock = store.lock(tenant, "local rename").await?;
    let plan = engine.plan(mode).await?;
    let applied = engine
        .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
        .await;
    store.unlock(tenant, &lock).await?;
    engine.shutdown().await;
    Ok(Converged {
        plan,
        applied,
        events: Vec::new(),
    })
}

/// Renaming a `local_file` that has a dependent (the dependent's `dependsOn`
/// follows the rename) must keep the file both resources manage.
async fn local_file_rename_with_a_dependent(reader_after: &str) -> TestResult {
    let directory = tempfile::tempdir()?;
    let (store, _database) = store().await?;
    let run = uuid::Uuid::new_v4().to_string();
    let tenant = TenantKey::try_new(format!("example.com/local-rename-dependent-{run}"), "web")?;
    let _cleanup = TenantCleanup::new(&tenant);
    let file = directory.path().join("site.conf");
    let reader = directory.path().join("reader.conf");
    let local_file = |path: &Path, content: &str, depends: &[&str]| {
        json!({"type": "local_file", "dependsOn": depends, "configuration": {
            "filename": path.to_string_lossy(),
            "content": content,
        }})
    };
    let before = json!({
        "old": local_file(&file, "hello", &[]),
        "reader": local_file(&reader, "r1", &["old"]),
    });
    let local = LocalProject {
        store: &store,
        tenant: &tenant,
        directory: directory.path(),
    };
    local_converge(&local, before, PlanMode::Apply)
        .await?
        .applied?;
    let after = json!({
        "new": local_file(&file, "hello", &[]),
        "reader": local_file(&reader, reader_after, &["new"]),
    });
    let renamed = local_converge(&local, after.clone(), PlanMode::Apply).await?;
    let plan = actions(&renamed.plan);
    renamed
        .applied
        .map_err(|error| format!("{error}: {plan:?}"))?;
    assert!(
        file.exists(),
        "the rename deleted the file it manages: {plan:?}"
    );
    assert_eq!(std::fs::read_to_string(&file)?, "hello");
    assert_eq!(std::fs::read_to_string(&reader)?, reader_after);
    let rows = store.list(&tenant).await?;
    assert_eq!(
        rows.iter()
            .map(|row| row.address.to_string())
            .collect::<Vec<_>>(),
        ["local_file.new", "local_file.reader"]
    );
    assert!(
        !local_converge(&local, after, PlanMode::Apply)
            .await?
            .plan
            .has_work()
    );
    local_converge(&local, json!({}), PlanMode::Destroy)
        .await?
        .applied?;
    assert!(!file.exists() && !reader.exists());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the local provider (CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER)"]
async fn local_file_rename_with_a_following_dependent_keeps_the_file() -> TestResult {
    local_file_rename_with_a_dependent("r1").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the local provider (CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER)"]
async fn local_file_rename_with_a_replaced_dependent_keeps_the_file() -> TestResult {
    local_file_rename_with_a_dependent("r2").await
}
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the local provider (CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER)"]
async fn local_file_rename_keeps_the_file_both_resources_manage() -> TestResult {
    let directory = tempfile::tempdir()?;
    let (store, _database) = store().await?;
    let run = uuid::Uuid::new_v4().to_string();
    let tenant = TenantKey::try_new(format!("example.com/local-rename-{run}"), "web")?;
    let _cleanup = TenantCleanup::new(&tenant);
    let file = directory.path().join("greeting.txt");
    let resources = |name: &str| {
        json!({name: {"type": "local_file", "configuration": {
            "filename": file.to_string_lossy(),
            "content": "hi",
        }}})
    };
    let converge = |resources: serde_json::Value, mode: PlanMode| {
        let store = Arc::clone(&store);
        let tenant = tenant.clone();
        let project = directory.path().to_path_buf();
        async move {
            let infrastructure: Infrastructure = serde_json::from_value(json!({
                "state": {"turso": {"url": "http://unused"}},
                "providers": {"local": {
                    "source": "hashicorp/local",
                    "path": environment_path("CUENV_INFRASTRUCTURE_TEST_LOCAL_PROVIDER")?,
                }},
                "resources": resources,
            }))?;
            let mut engine = InfrastructureEngine::new(EngineSetup {
                tenant: tenant.clone(),
                store: Arc::clone(&store),
                infrastructure,
                options: engine_options(&project, &Cancellation::default()),
            });
            let lock = store.lock(&tenant, "local rename").await?;
            let plan = engine.plan(mode).await?;
            let applied = engine
                .apply(&plan, ApplyContext { lock: &lock }, &mut |_| {})
                .await;
            store.unlock(&tenant, &lock).await?;
            engine.shutdown().await;
            TestResult::Ok(Converged {
                plan,
                applied,
                events: Vec::new(),
            })
        }
    };
    converge(resources("old"), PlanMode::Apply).await?.applied?;
    assert_eq!(std::fs::read_to_string(&file)?, "hi");

    // Same file, new key: the old resource is deleted before the new one is
    // created, so the file the two share still exists afterwards.
    let renamed = converge(resources("new"), PlanMode::Apply).await?;
    assert_eq!(
        actions(&renamed.plan),
        vec![
            ("local_file.old".to_string(), Action::Delete),
            ("local_file.new".to_string(), Action::Create),
        ]
    );
    renamed.applied?;
    assert!(file.exists(), "the rename deleted the file it manages");
    assert_eq!(std::fs::read_to_string(&file)?, "hi");
    let rows = store.list(&tenant).await?;
    assert_eq!(
        rows.iter()
            .map(|row| row.address.to_string())
            .collect::<Vec<_>>(),
        ["local_file.new"]
    );
    converge(json!({}), PlanMode::Destroy).await?.applied?;
    assert!(!file.exists());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_an_identity_handoff_deletes_the_old_object_before_the_new_one_takes_its_identity()
-> TestResult {
    let fake = Fake::new().await?;
    // `a` holds the object K.
    fake.converge(&json!({"a": obj(&json!({"key": "K"}))}), PlanMode::Apply)
        .await?
        .applied?;
    fake.clear_journal()?;
    // `c` takes K over, and `a` is replaced to hold another object, after `c`.
    let second = json!({
        "c": obj(&json!({"key": "K"})),
        "a": obj_after("c", &json!({"key": "A2"})),
    });
    let run = fake.converge(&second, PlanMode::Apply).await?;
    let plan = actions(&run.plan);
    assert!(plan.contains(&("fake_obj.a".to_string(), Action::Replace)));
    assert!(plan.contains(&("fake_obj.c".to_string(), Action::Create)));
    run.applied?;
    // The old object of `a` went first; creating `c` before it would fail with
    // "already exists", or lose K to the delete.
    let changes = fake.changes();
    assert_eq!(changes.len(), 3, "{changes:?}");
    assert!(changes[0].starts_with("obj: Delete key=K"), "{changes:?}");
    assert!(changes[1].starts_with("obj: Create key=K"), "{changes:?}");
    assert!(changes[2].starts_with("obj: Create key=A2"), "{changes:?}");
    assert!(fake.exists("K") && fake.exists("A2"));
    assert_eq!(fake.addresses().await?, ["fake_obj.a", "fake_obj.c"]);
    assert_eq!(fake.record("c").await?.state["key"], "K");
    assert!(
        !fake
            .converge(&second, PlanMode::Apply)
            .await?
            .plan
            .has_work()
    );
    fake.converge(&second, PlanMode::Destroy).await?.applied?;
    assert!(!fake.exists("K") && !fake.exists("A2"));
    Ok(())
}

// Secrets in resource configuration (#570)

/// Hands out one value for every secret, or fails, and counts its calls.
struct FixedSecret {
    value: Option<&'static str>,
    calls: std::sync::atomic::AtomicUsize,
}

impl FixedSecret {
    fn new(value: Option<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            value,
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl SecretResolver for FixedSecret {
    async fn resolve(&self, secret: &SecretReference) -> Result<String, SecretFailure> {
        assert_eq!(secret.resolver(), "exec");
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.value
            .map(str::to_string)
            .ok_or_else(|| SecretFailure::new("the command exited with status 1"))
    }
}

fn secret_consumer() -> serde_json::Value {
    json!({"consumer": nested_token_consumer(&json!({
        "resolver": "exec",
        "command": "print-cloudflare-root-token",
    }))})
}

const ROOT_TOKEN: &str = "fake-cloudflare-root-token-91c2";
const ROTATED_TOKEN: &str = "fake-cloudflare-rotated-token-5d07";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_secret_argument_is_resolved_once_masked_and_recorded_sensitive() -> TestResult {
    let mut fake = Fake::new().await?;
    let resolver = FixedSecret::new(Some(ROOT_TOKEN));
    fake.secrets = Some(Arc::new(Secrets::new(resolver.clone())));
    let resources = secret_consumer();

    let run = fake.converge(&resources, PlanMode::Apply).await?;
    run.applied?;
    let [change] = run.plan.changes.as_slice() else {
        return Err("expected one change".into());
    };
    assert_eq!(change.action, Action::Create);
    assert_eq!(change.sensitive, ["config"]);
    let rendered = cuenv_infrastructure::render_plan(&run.plan);
    assert!(rendered.contains("+ config = (sensitive)"), "{rendered}");
    assert!(!rendered.contains(ROOT_TOKEN), "{rendered}");
    assert!(!cuenv_events::redact(ROOT_TOKEN).contains(ROOT_TOKEN));
    // The provider got the value, and state keeps it, marked sensitive.
    let record = fake.record("consumer").await?;
    assert_eq!(record.state["config"]["token"], ROOT_TOKEN);
    assert_eq!(record.sensitive_attributes, ["config"]);
    assert!(!fake.journal().contains(ROOT_TOKEN));

    // The same secret plans no change and is not resolved again.
    let unchanged = fake.plan(&resources).await?;
    assert!(!unchanged.has_changes());
    assert_eq!(resolver.calls(), 1);

    // A rotated secret is a change, shown without either value.
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(
        ROTATED_TOKEN,
    )))));
    let rotated = fake.converge(&resources, PlanMode::Apply).await?;
    rotated.applied?;
    let [change] = rotated.plan.changes.as_slice() else {
        return Err("expected one change".into());
    };
    assert!(change.action.changes_infrastructure());
    let rendered = cuenv_infrastructure::render_plan(&rotated.plan);
    assert!(rendered.contains("(sensitive)"), "{rendered}");
    assert!(!rendered.contains(ROOT_TOKEN) && !rendered.contains(ROTATED_TOKEN));
    assert_eq!(
        fake.record("consumer").await?.state["config"]["token"],
        ROTATED_TOKEN
    );

    // Destroying needs no resource argument, so nothing is resolved.
    let untouched = FixedSecret::new(Some("never-resolved"));
    fake.secrets = Some(Arc::new(Secrets::new(untouched.clone())));
    let destroyed = fake.converge(&resources, PlanMode::Destroy).await?;
    destroyed.applied?;
    assert_eq!(untouched.calls(), 0);
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_secret_argument_echoed_by_validation_is_redacted() -> TestResult {
    let mut fake = Fake::new().await?;
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(
        "fake-echoed-secret-value-0b4e",
    )))));
    fake.set_flag("token-consumer-fail-validation")?;
    let error = fake
        .plan(&secret_consumer())
        .await
        .expect_err("validation rejects the known token");
    let rendered = error.to_string();
    assert!(rendered.contains("rejected"), "{rendered}");
    assert!(
        !rendered.contains("fake-echoed-secret-value-0b4e"),
        "{rendered}"
    );
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_unresolvable_secret_stops_the_plan_before_any_provider_call() -> TestResult {
    let mut fake = Fake::new().await?;
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(None))));
    let error = fake
        .plan(&secret_consumer())
        .await
        .expect_err("an unresolvable secret stops the plan");
    let error = error
        .downcast_ref::<InfrastructureError>()
        .ok_or("expected an infrastructure error")?;
    assert!(matches!(error, InfrastructureError::Secret { .. }));
    assert_eq!(
        error.to_string(),
        "fake_token_consumer.consumer configuration.config.token: cannot resolve the exec \
         secret: the command exited with status 1"
    );
    assert!(fake.journal().is_empty(), "{}", fake.journal());
    Ok(())
}

fn write_only_resource(version: u64) -> serde_json::Value {
    json!({"thing":{"type":"fake_write_only", "configuration":{
        "value_wo":{"resolver":"exec","command":"resolve-write-only-test","writeOnly":true},
        "value_wo_version":version,
    }}})
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_marked_ordinary_argument_fails_before_resolution_or_provider_calls() -> TestResult {
    let mut fake = Fake::new().await?;
    let resolver = FixedSecret::new(Some(ROOT_TOKEN));
    fake.secrets = Some(Arc::new(Secrets::new(resolver.clone())));
    let resources = json!({"thing":{"type":"fake_write_only", "configuration":{
        "value":{"resolver":"exec","command":"must-not-run","writeOnly":true},
        "value_wo_version":1,
    }}});
    let error = fake
        .plan(&resources)
        .await
        .expect_err("ordinary fields cannot be write-only");
    assert!(
        error
            .to_string()
            .contains("marked write-only by the provider schema"),
        "{error}"
    );
    assert_eq!(resolver.calls(), 0);
    assert!(fake.journal().is_empty(), "{}", fake.journal());
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_value_lifecycle_and_manual_rotation() -> TestResult {
    let mut fake = Fake::new().await?;
    let resolver = FixedSecret::new(Some(ROOT_TOKEN));
    fake.secrets = Some(Arc::new(Secrets::new(resolver.clone())));
    let resources = write_only_resource(1);
    let run = fake.converge(&resources, PlanMode::Apply).await?;
    run.applied?;
    assert_eq!(resolver.calls(), 1);
    let rendered = cuenv_infrastructure::render_plan(&run.plan);
    assert!(rendered.contains("value_wo = (write-only)"), "{rendered}");
    assert!(!rendered.contains(ROOT_TOKEN));
    assert!(!format!("{:?}", run.plan).contains(ROOT_TOKEN));
    let record = fake.record("thing").await?;
    assert!(record.state["value_wo"].is_null());
    assert!(record.state["value"].is_null());
    assert!(!serde_json::to_string(&record)?.contains(ROOT_TOKEN));
    let journal = fake.journal();
    assert!(
        journal.contains("write_only: Validate received=true"),
        "{journal}"
    );
    assert!(
        journal.contains("write_only: Plan received=true state_null=true"),
        "{journal}"
    );
    assert!(
        journal.contains("write_only: Create received=true"),
        "{journal}"
    );
    assert!(!journal.contains(ROOT_TOKEN));

    let unchanged = fake.plan(&resources).await?;
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(
        ROTATED_TOKEN,
    )))));
    let rotated = fake.plan(&resources).await?;
    assert!(!rotated.has_changes());
    assert_eq!(unchanged.digest(), rotated.digest());
    let updated = fake
        .converge(&write_only_resource(2), PlanMode::Apply)
        .await?;
    assert_eq!(updated.plan.summary().update, 1);
    let text = cuenv_infrastructure::render_plan(&updated.plan);
    assert!(text.contains("value_wo = (write-only)"));
    assert!(text.contains("value_wo_version = 1 -> 2"), "{text}");
    updated.applied?;
    assert_eq!(fake.record("thing").await?.state["value_wo_version"], 2);
    assert!(fake.journal().contains("write_only: Update received=true"));

    let untouched = FixedSecret::new(None);
    fake.secrets = Some(Arc::new(Secrets::new(untouched.clone())));
    fake.converge(&resources, PlanMode::Destroy)
        .await?
        .applied?;
    assert_eq!(untouched.calls(), 0);
    assert_eq!(
        fake.store.list(&fake.tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

fn write_only_reference_configuration(version: u64, name: &str) -> serde_json::Value {
    json!({"resources": {
        "producer": {"type": "fake_token_source", "configuration": {"name": name}},
        "thing": {"type": "fake_write_only", "configuration": {
            "value_wo": native_resource("fake_token_source.producer", "token"),
            "value_wo_version": version,
        }},
    }})
}

fn sha256_hex(value: &str) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_write_only_argument_takes_an_output_reference_and_never_stores_it() -> TestResult {
    let fake = Fake::new().await?;
    let configuration = write_only_reference_configuration(1, "first");
    let planned = fake.plan_configuration(&configuration).await?;
    let rendered = cuenv_infrastructure::render_plan(&planned);
    assert!(rendered.contains("value_wo = (write-only)"), "{rendered}");
    // The producer has not run, so the value is still unknown and nothing reached the provider.
    assert!(
        !fake.journal().contains("write_only: Plan received=true"),
        "{}",
        fake.journal()
    );

    let run = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    run.applied?;
    let producer = fake.record("producer").await?;
    let token = producer.state["token"]
        .as_str()
        .ok_or("producer token missing")?
        .to_owned();
    let consumer = fake.record("thing").await?;
    assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
    assert!(consumer.state["value_wo"].is_null());
    assert!(consumer.state["value"].is_null());
    assert!(!serde_json::to_string(&consumer)?.contains(&token));
    let rendered = cuenv_infrastructure::render_plan(&run.plan);
    assert!(!rendered.contains(&token), "{rendered}");
    let consumer_change = run
        .plan
        .changes
        .iter()
        .find(|change| change.address.name == "thing")
        .ok_or("consumer not planned")?;
    assert!(!format!("{consumer_change:?}").contains(&token));
    let journal = fake.journal();
    assert!(
        journal.contains("write_only: Create received=true"),
        "{journal}"
    );
    assert!(
        journal.contains(&format!("write_only: Create sha256={}", sha256_hex(&token))),
        "the provider did not receive the producer's token: {journal}"
    );
    assert!(!journal.contains(&token), "the journal exposed the token");

    // The value is not state: nothing changes until the companion version does.
    let unchanged = fake.plan_configuration(&configuration).await?;
    assert!(!unchanged.has_changes());
    let bumped = write_only_reference_configuration(2, "first");
    let updated = fake
        .converge_configuration(&bumped, PlanMode::Apply)
        .await?;
    assert_eq!(updated.plan.summary().update, 1);
    updated.applied?;
    let journal = fake.journal();
    assert!(
        journal.contains(&format!("write_only: Update sha256={}", sha256_hex(&token))),
        "{journal}"
    );
    assert_eq!(fake.record("thing").await?.state["value_wo_version"], 2);
    assert!(fake.record("thing").await?.state["value_wo"].is_null());
    fake.converge_configuration(&bumped, PlanMode::Destroy)
        .await?
        .applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_write_only_reference_to_an_unchanged_source_is_read_from_state() -> TestResult {
    let fake = Fake::new().await?;
    let first = write_only_reference_configuration(1, "stable");
    fake.converge_configuration(&first, PlanMode::Apply)
        .await?
        .applied?;
    let token = fake.record("producer").await?.state["token"]
        .as_str()
        .ok_or("producer token missing")?
        .to_owned();
    // The source is not changing, so its output is known while planning. The
    // value still comes from recorded state at apply, never from the plan.
    let second = write_only_reference_configuration(2, "stable");
    let plan = fake.plan_configuration(&second).await?;
    assert_eq!(plan.summary().update, 1);
    let consumer = plan
        .changes
        .iter()
        .find(|change| change.address.name == "thing")
        .ok_or("consumer not planned")?;
    assert!(!format!("{consumer:?}").contains(&token));
    fake.converge_configuration(&second, PlanMode::Apply)
        .await?
        .applied?;
    assert!(
        fake.journal()
            .contains(&format!("write_only: Update sha256={}", sha256_hex(&token)))
    );
    assert!(!fake.journal().contains(&token));
    Ok(())
}

fn ephemeral_configuration(version: u64) -> serde_json::Value {
    json!({
        "ephemeral": {"key": {"type": "fake_ephemeral_key", "configuration": {"name": "alpha"}}},
        "resources": {"thing": {"type": "fake_write_only", "configuration": {
            "value_wo": native_ephemeral("fake_ephemeral_key.key", "value"),
            "value_wo_version": version,
        }}},
    })
}

/// What the fake provider's ephemeral key holds: it is derived from the
/// provider's directory, so a test can name it without the provider echoing it.
fn ephemeral_secret(fake: &Fake, name: &str) -> String {
    let directory = fake
        .directory
        .path()
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    format!("ephemeral-secret-{directory}-{name}")
}

fn position(journal: &str, needle: &str) -> usize {
    let found = journal.find(needle);
    assert!(
        found.is_some(),
        "{needle:?} is not in the journal:\n{journal}"
    );
    found.unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_resource_opens_at_apply_feeds_a_write_only_argument_and_closes()
-> TestResult {
    let fake = Fake::new().await?;
    let secret = ephemeral_secret(&fake, "alpha");
    let configuration = ephemeral_configuration(1);

    // Planning validates the configuration and never opens the resource.
    let planned = fake.plan_configuration(&configuration).await?;
    assert_eq!(planned.summary().create, 1);
    let journal = fake.journal();
    assert!(
        journal.contains("ephemeral: Validate known=true"),
        "{journal}"
    );
    assert!(!journal.contains("ephemeral: Open"), "{journal}");
    assert!(!journal.contains("ephemeral: Close"), "{journal}");
    assert!(!cuenv_infrastructure::render_plan(&planned).contains(&secret));

    let run = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    run.applied?;
    let journal = fake.journal();
    let opened = position(&journal, "ephemeral: Open name=alpha");
    let created = position(
        &journal,
        &format!("write_only: Create sha256={}", sha256_hex(&secret)),
    );
    let closed = position(&journal, "ephemeral: Close lease=\"lease-alpha\"");
    assert!(opened < created && created < closed, "{journal}");
    assert!(!journal.contains(&secret), "the journal exposed the value");
    let consumer = fake.record("thing").await?;
    assert!(!serde_json::to_string(&consumer)?.contains(&secret));
    assert!(consumer.state["value_wo"].is_null());
    assert!(!format!("{:?}", run.plan).contains(&secret));
    assert!(!cuenv_infrastructure::render_plan(&run.plan).contains(&secret));

    // An ephemeral value is not state: nothing changes until the version does,
    // and planning again opens nothing.
    assert!(!fake.plan_configuration(&configuration).await?.has_changes());
    assert_eq!(fake.journal().matches("ephemeral: Open").count(), 1);
    let bumped = ephemeral_configuration(2);
    let updated = fake
        .converge_configuration(&bumped, PlanMode::Apply)
        .await?;
    assert_eq!(updated.plan.summary().update, 1);
    updated.applied?;
    let journal = fake.journal();
    assert_eq!(journal.matches("ephemeral: Open").count(), 2, "{journal}");
    assert_eq!(journal.matches("ephemeral: Close").count(), 2, "{journal}");
    assert!(
        journal.contains(&format!(
            "write_only: Update sha256={}",
            sha256_hex(&secret)
        )),
        "{journal}"
    );
    fake.converge_configuration(&bumped, PlanMode::Destroy)
        .await?
        .applied?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_resource_is_closed_when_the_run_fails_and_never_echoed() -> TestResult {
    let fake = Fake::new().await?;
    let secret = ephemeral_secret(&fake, "alpha");
    // The provider rejects the received value, echoing it.
    fake.set_flag("write-only-fail-validation")?;
    let run = fake
        .converge_configuration(&ephemeral_configuration(1), PlanMode::Apply)
        .await?;
    let error = run.applied.expect_err("the consumer is rejected");
    assert!(!format!("{error:?}").contains(&secret), "{error:?}");
    assert!(!error.to_string().contains(&secret), "{error}");
    let journal = fake.journal();
    assert!(journal.contains("ephemeral: Open"), "{journal}");
    assert!(journal.contains("ephemeral: Close"), "{journal}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_unknown_result_is_refused_and_still_closed() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("ephemeral-unknown-result")?;
    let run = fake
        .converge_configuration(&ephemeral_configuration(1), PlanMode::Apply)
        .await?;
    let error = run.applied.expect_err("an unknown result is refused");
    assert!(error.to_string().contains("null or unknown"), "{error}");
    assert!(fake.journal().contains("ephemeral: Close"));
    assert_eq!(fake.store.list(&fake.tenant).await?.len(), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_open_failure_is_reported_and_nothing_is_closed() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("ephemeral-fail-open")?;
    let run = fake
        .converge_configuration(&ephemeral_configuration(1), PlanMode::Apply)
        .await?;
    let error = run.applied.expect_err("open fails");
    assert!(
        error.to_string().contains("ephemeral open rejected"),
        "{error}"
    );
    assert!(!fake.journal().contains("ephemeral: Close"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_close_failure_fails_an_otherwise_successful_apply() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("ephemeral-fail-close")?;
    let run = fake
        .converge_configuration(&ephemeral_configuration(1), PlanMode::Apply)
        .await?;
    let error = run.applied.expect_err("close fails");
    assert!(
        error
            .to_string()
            .contains("closing ephemeral resources failed"),
        "{error:#?}"
    );
    // The change itself was recorded.
    fake.record("thing").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_output_reaches_only_write_only_arguments_and_ephemeral_resources()
-> TestResult {
    let fake = Fake::new().await?;
    let ordinary = json!({
        "ephemeral": {"key": {"type": "fake_ephemeral_key", "configuration": {"name": "alpha"}}},
        "resources": {"thing": {"type": "fake_write_only", "configuration": {
            "value": native_ephemeral("fake_ephemeral_key.key", "value"),
        }}},
    });
    let error = fake
        .plan_configuration(&ordinary)
        .await
        .expect_err("an ordinary argument cannot take an ephemeral output");
    assert!(
        error.to_string().contains("exists only while apply runs"),
        "{error}"
    );
    let data = json!({
        "ephemeral": {"key": {"type": "fake_ephemeral_key", "configuration": {"name": "alpha"}}},
        "data": {"lookup": {"type": "fake_lookup", "configuration": {
            "name": native_ephemeral("fake_ephemeral_key.key", "value"),
        }}},
    });
    let error = fake
        .plan_configuration(&data)
        .await
        .expect_err("a data source cannot take an ephemeral output");
    assert!(
        error.to_string().contains("exists only while apply runs"),
        "{error}"
    );
    assert!(!fake.journal().contains("ephemeral: Open"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_ephemeral_resource_chains_into_another_and_renews_when_due() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("ephemeral-renew")?;
    fake.set_flag("write-only-slow")?;
    let root = ephemeral_secret(&fake, "root");
    let derived = ephemeral_secret(&fake, &root);
    let configuration = json!({
        "ephemeral": {
            "base": {"type": "fake_ephemeral_key", "configuration": {"name": "root"}},
            "derived": {"type": "fake_ephemeral_key", "configuration": {
                "name": native_ephemeral("fake_ephemeral_key.base", "value"),
            }},
        },
        "resources": {
            "first": {"type": "fake_write_only", "configuration": {
                "value_wo": native_ephemeral("fake_ephemeral_key.derived", "value"),
                "value_wo_version": 1,
            }},
            "second": {"type": "fake_write_only", "configuration": {
                "value_wo": native_ephemeral("fake_ephemeral_key.derived", "value"),
                "value_wo_version": 1,
            }},
        },
    });
    fake.converge_configuration(&configuration, PlanMode::Apply)
        .await?
        .applied?;
    let journal = fake.journal();
    // The derived resource's name is the base resource's output.
    assert!(
        position(&journal, "ephemeral: Open name=root")
            < position(&journal, &format!("ephemeral: Open name={root}"))
    );
    assert_eq!(
        journal
            .matches(&format!(
                "write_only: Create sha256={}",
                sha256_hex(&derived)
            ))
            .count(),
        2,
        "{journal}"
    );
    // The first operation outlasted the one-second leases.
    assert!(
        journal.contains("ephemeral: Renew lease=\"lease-root\""),
        "{journal}"
    );
    assert_eq!(journal.matches("ephemeral: Open").count(), 2, "{journal}");
    assert_eq!(journal.matches("ephemeral: Close").count(), 2, "{journal}");
    // Newest first: the derived resource closes before the one it came from.
    let derived_close = position(
        &journal,
        &format!("ephemeral: Close lease=\"lease-{root}\""),
    );
    let base_close = position(&journal, "ephemeral: Close lease=\"lease-root\"");
    assert!(derived_close < base_close, "{journal}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_provider_echo_never_enters_state_or_recovery() -> TestResult {
    for mode in ["write-only-echo-plan", "write-only-echo-apply"] {
        for format in ["message-pack", "write-only-json", "write-only-unknown"] {
            let mut fake = Fake::new().await?;
            fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(ROOT_TOKEN)))));
            fake.set_flag(mode)?;
            if format != "message-pack" {
                fake.set_flag(format)?;
            }
            let error = match fake
                .converge(&write_only_resource(1), PlanMode::Apply)
                .await
            {
                Ok(run) => run.applied.expect_err("invalid apply result must fail"),
                Err(error) => *error
                    .downcast::<InfrastructureError>()
                    .map_err(|_| "expected infrastructure error")?,
            };
            assert!(error.to_string().contains("write-only"), "{error}");
            assert!(!error.to_string().contains(ROOT_TOKEN));
            // A refused apply response is an uncertain outcome: no record,
            // but an in-flight marker (without values) fences other runners.
            let records = fake.store.list(&fake.tenant).await?;
            let markers: Vec<_> = records
                .iter()
                .filter(|record| record.address.resource_type == "cuenv_inflight")
                .collect();
            assert_eq!(markers.len(), records.len(), "{records:?}");
            assert_eq!(markers.len(), usize::from(mode == "write-only-echo-apply"));
            for marker in markers {
                assert!(!marker.state.to_string().contains(ROOT_TOKEN));
            }
            let engine = fake.engine(&write_only_resource(1), &Cancellation::default())?;
            assert_eq!(
                engine.unrecorded_store()?.list(&fake.tenant)?,
                [] as [cuenv_infrastructure::UnrecordedRecord; 0]
            );
            engine.shutdown().await;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_replacement_at_null_state_path_is_preserved() -> TestResult {
    let mut fake = Fake::new().await?;
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(ROOT_TOKEN)))));
    let resources = write_only_resource(1);
    fake.converge(&resources, PlanMode::Apply).await?.applied?;
    fake.set_flag("write-only-replace")?;
    let plan = fake.plan(&resources).await?;
    assert_eq!(plan.summary().replace, 1);
    assert_eq!(plan.changes[0].requires_replace, ["value_wo"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_short_and_escaped_diagnostics_are_redacted() -> TestResult {
    for secret in ["xy", "short\nq\n<&>\\\""] {
        let mut fake = Fake::new().await?;
        fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(secret)))));
        fake.set_flag("write-only-fail-validation")?;
        let error = fake
            .plan(&write_only_resource(1))
            .await
            .expect_err("validation must reject");
        assert!(!error.to_string().contains(secret));
        assert!(!error.to_string().contains("\nq\n"));
        assert_eq!(
            fake.store.list(&fake.tenant).await?,
            [] as [cuenv_infrastructure::ManagedResource; 0]
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider (CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER)"]
async fn fake_write_only_reference_failure_never_echoes_the_value() -> TestResult {
    let fake = Fake::new().await?;
    fake.set_flag("write-only-fail-validation")?;
    let configuration = write_only_reference_configuration(1, "echo");
    let run = fake
        .converge_configuration(&configuration, PlanMode::Apply)
        .await?;
    let error = run.applied.expect_err("validation must reject the value");
    let token = fake.record("producer").await?.state["token"]
        .as_str()
        .ok_or("producer token missing")?
        .to_owned();
    assert!(
        error
            .to_string()
            .contains("validate fake_write_only.thing after resolving references"),
        "the provider's own validation should have failed: {error}"
    );
    assert!(!error.to_string().contains(&token), "{error}");
    assert!(!fake.journal().contains(&token));
    assert!(
        fake.record("thing").await.is_err(),
        "the rejected consumer must not be recorded"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_bad_update_retains_exact_prior_record() -> TestResult {
    let mut fake = Fake::new().await?;
    fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(ROOT_TOKEN)))));
    fake.converge(&write_only_resource(1), PlanMode::Apply)
        .await?
        .applied?;
    let before = fake.record("thing").await?;
    fake.set_flag("write-only-echo-apply")?;
    let run = fake
        .converge(&write_only_resource(2), PlanMode::Apply)
        .await?;
    assert!(run.applied.is_err());
    assert_eq!(fake.record("thing").await?, before);
    let engine = fake.engine(&write_only_resource(1), &Cancellation::default())?;
    assert_eq!(
        engine.unrecorded_store()?.list(&fake.tenant)?,
        [] as [cuenv_infrastructure::UnrecordedRecord; 0]
    );
    engine.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_refresh_and_upgrade_reject_non_null_slots() -> TestResult {
    for flag in ["write-only-echo-read", "write-only-echo-upgrade"] {
        let mut fake = Fake::new().await?;
        fake.secrets = Some(Arc::new(Secrets::new(FixedSecret::new(Some(ROOT_TOKEN)))));
        fake.converge(&write_only_resource(1), PlanMode::Apply)
            .await?
            .applied?;
        let before = fake.record("thing").await?;
        fake.set_flag(flag)?;
        let untouched = FixedSecret::new(None);
        fake.secrets = Some(Arc::new(Secrets::new(untouched.clone())));
        let Err(error) = fake
            .converge(&write_only_resource(1), PlanMode::Destroy)
            .await
        else {
            return Err("destroy refresh must reject invalid write-only state".into());
        };
        assert!(error.to_string().contains("non-null write-only"), "{error}");
        assert_eq!(untouched.calls(), 0);
        assert_eq!(fake.record("thing").await?, before);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and sqld"]
async fn fake_write_only_import_never_resolves_and_refuses_echoes() -> TestResult {
    for echo in [
        None,
        Some("write-only-echo-import"),
        Some("write-only-echo-read"),
    ] {
        let mut fake = Fake::new().await?;
        let untouched = FixedSecret::new(None);
        fake.secrets = Some(Arc::new(Secrets::new(untouched.clone())));
        if let Some(flag) = echo {
            fake.set_flag(flag)?;
        }
        let mut engine = fake.engine(&write_only_resource(1), &Cancellation::default())?;
        let lock = fake.store.lock(&fake.tenant, "write-only import").await?;
        let imported = engine
            .import(
                &cuenv_infrastructure::ResourceAddress::new("fake_write_only", "thing"),
                "write-only-object",
                &lock,
            )
            .await;
        fake.store.unlock(&fake.tenant, &lock).await?;
        assert_eq!(untouched.calls(), 0);
        if echo.is_some() {
            assert!(imported.is_err());
            assert_eq!(
                fake.store.list(&fake.tenant).await?,
                [] as [cuenv_infrastructure::ManagedResource; 0]
            );
            assert_eq!(
                engine.unrecorded_store()?.list(&fake.tenant)?,
                [] as [cuenv_infrastructure::UnrecordedRecord; 0]
            );
        } else {
            imported?;
            assert!(fake.record("thing").await?.state["value_wo"].is_null());
        }
        engine.shutdown().await;
    }
    Ok(())
}
