//! Every 1.x release reads the infrastructure state that 0.x and 1.0 wrote.
//!
//! `tests/state-compat/<version>/` holds the files that release's own writers
//! produced: the object-storage state document (S3 and R2, from 0.62.0) and
//! the recovery file of an unrecorded change (from 0.57.0). `1.0/` holds what
//! the 1.0 writers produce, with a later release's extra fields. The SQL
//! backends (Turso and D1) keep the same promise through the databases in
//! `tests/state-compat/sql/`, loaded by `state::d1` tests. All of them are
//! committed bytes: do not regenerate them to make a test pass. A change that
//! stops one of them loading breaks the promise of
//! `docs/src/content/docs/reference/stability.md`. `tests/state-compat/README.md`
//! says how they were made.

use std::error::Error;
use std::path::{Path, PathBuf};

use cuenv_infrastructure::TenantKey;
use cuenv_infrastructure::fake::FakeS3;
use cuenv_infrastructure::state::object::document::StateDocument;
use cuenv_infrastructure::state::object::key::TenantPath;
use cuenv_infrastructure::state::object::{
    AddressingChoice, Credentials, ObjectStateStore, ObjectStoreConfiguration,
};
use cuenv_infrastructure::state::{ManagedResource, ResourceAddress, StateStore};
use cuenv_infrastructure::unrecorded::UnrecordedStore;

/// Releases whose object-storage state document is committed: the first to
/// write one, the last before the write format gained its second revision, the
/// last release that changed the document's code, and the last release.
const OBJECT_RELEASES: [&str; 4] = ["0.62.0", "0.72.0", "0.84.0", "0.94.0"];

/// Every release that changed how a recovery file is written, and the last.
const RECOVERY_RELEASES: [&str; 8] = [
    "0.57.0", "0.61.0", "0.62.0", "0.72.0", "0.77.0", "0.78.0", "0.84.0", "0.94.0",
];

type Outcome = Result<(), Box<dyn Error>>;

fn fixture_of(version: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/state-compat")
        .join(version)
        .join(name)
}

fn tenant() -> Result<TenantKey, Box<dyn Error>> {
    Ok(TenantKey::with_environment(
        "example.com/shop",
        "shop",
        "production",
    )?)
}

fn decode_of(
    version: &str,
    name: &str,
    tenant: &TenantKey,
) -> Result<StateDocument, Box<dyn Error>> {
    let bytes = std::fs::read(fixture_of(version, name))?;
    let path = TenantPath::try_new(None, "cuenv", tenant)?;
    Ok(StateDocument::decode(&bytes, &path, "state.json")?)
}

fn decode(name: &str, tenant: &TenantKey) -> Result<StateDocument, Box<dyn Error>> {
    decode_of("1.0", name, tenant)
}

fn missing(what: &str) -> Box<dyn Error> {
    format!("the fixture has no {what}").into()
}

#[test]
fn the_object_state_document_of_1_0_loads_with_every_record() -> Outcome {
    let document = decode("object-state.json", &tenant()?)?;
    assert_eq!((document.format.read, document.format.write), (1, 1));
    assert_eq!(document.serial, 7);

    let addresses: Vec<String> = document
        .resources()?
        .iter()
        .map(|resource| resource.address.to_string())
        .collect();
    assert_eq!(
        addresses,
        ["cloudflare_dns_record.www", "random_pet.mascot"]
    );

    let pet = document
        .resource(&ResourceAddress::new("random_pet", "mascot"))?
        .ok_or_else(|| missing("random_pet.mascot"))?;
    assert_eq!(pet.state["id"], "gentle-otter");
    assert_eq!(pet.state["length"], 2);
    assert_eq!(pet.private, b"opaque private bytes");

    let record = document
        .resource(&ResourceAddress::new("cloudflare_dns_record", "www"))?
        .ok_or_else(|| missing("cloudflare_dns_record.www"))?;
    assert_eq!(
        record.provider_source,
        "registry.terraform.io/cloudflare/cloudflare"
    );
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.dependencies, ["random_pet.mascot"]);
    assert_eq!(record.sensitive_attributes, ["token"]);
    assert!(record.tainted);
    assert_eq!(
        record.identity.ok_or_else(|| missing("identity"))?["zone_id"],
        "z1"
    );
    assert_eq!(record.state["ttl"], 300);
    Ok(())
}

#[test]
fn a_locked_document_with_history_and_unknown_fields_loads_and_keeps_them() -> Outcome {
    let document = decode("object-state-locked.json", &tenant()?)?;
    assert_eq!(document.format.write, 2);
    assert_eq!(
        document
            .lock
            .as_ref()
            .ok_or_else(|| missing("lock"))?
            .holder,
        "ci@runner"
    );
    assert_eq!(
        document
            .last_writer
            .as_ref()
            .ok_or_else(|| missing("last writer"))?
            .instance,
        "/work/shop:cuenv"
    );
    assert_eq!(
        document
            .origin
            .as_ref()
            .ok_or_else(|| missing("origin"))?
            .kind,
        "migration"
    );
    assert_eq!(document.resources()?.len(), 2);

    // A field a later cuenv added survives a rewrite.
    let again: serde_json::Value = serde_json::from_slice(&document.encode()?)?;
    assert_eq!(again["futureField"]["added"], "by a later cuenv");
    Ok(())
}

#[test]
fn a_document_of_another_tenant_is_still_refused() -> Outcome {
    let other = TenantKey::with_environment("example.com/shop", "shop", "staging")?;
    assert!(decode("object-state.json", &other).is_err());
    Ok(())
}

/// Put a committed recovery file where the store looks for them. The store
/// keeps its directories and files private to the user, which a checkout does
/// not preserve, so the modes are set here.
fn install_recovery_file(
    version: &str,
    tenant: &TenantKey,
) -> Result<(tempfile::TempDir, UnrecordedStore), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let store = UnrecordedStore::at(root.path().join("unrecorded"));
    let directory = store.tenant_directory(tenant);
    std::fs::create_dir_all(&directory)?;
    let file = directory.join("20261223T110535.406901086Z-5f0c5d3e8f1a4c539a3c0d6f7f7c2b11.json");
    std::fs::copy(fixture_of(version, "unrecorded-change.json"), &file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (private, mode) in [
            (store.root(), 0o700),
            (directory.as_path(), 0o700),
            (file.as_path(), 0o600),
        ] {
            std::fs::set_permissions(private, std::fs::Permissions::from_mode(mode))?;
        }
    }
    Ok((root, store))
}

#[test]
fn the_recovery_file_of_1_0_is_listed_with_its_record() -> Outcome {
    let tenant = tenant()?;
    let (_root, store) = install_recovery_file("1.0", &tenant)?;
    let pending = store.list(&tenant)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].record.address.to_string(), "random_pet.mascot");
    assert_eq!(pending[0].record.state["id"], "gentle-otter");
    assert!(store.has_pending(&tenant)?);
    Ok(())
}

/// The two records every committed document holds.
fn assert_the_records(document: &StateDocument) -> Outcome {
    let addresses: Vec<String> = document
        .resources()?
        .iter()
        .map(|resource| resource.address.to_string())
        .collect();
    assert_eq!(
        addresses,
        ["cloudflare_dns_record.www", "random_pet.mascot"]
    );
    let pet = document
        .resource(&ResourceAddress::new("random_pet", "mascot"))?
        .ok_or_else(|| missing("random_pet.mascot"))?;
    assert_eq!(pet.state["id"], "gentle-otter");
    assert_eq!(pet.private, b"opaque private bytes");
    let record = document
        .resource(&ResourceAddress::new("cloudflare_dns_record", "www"))?
        .ok_or_else(|| missing("cloudflare_dns_record.www"))?;
    assert_eq!(
        record.provider_source,
        "registry.terraform.io/cloudflare/cloudflare"
    );
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.dependencies, ["random_pet.mascot"]);
    assert_eq!(record.sensitive_attributes, ["token"]);
    assert!(record.tainted);
    assert_eq!(
        record.identity.ok_or_else(|| missing("identity"))?["zone_id"],
        "z1"
    );
    assert_eq!(record.state["ttl"], 300);
    Ok(())
}

#[test]
fn the_object_state_of_every_released_version_loads_with_every_record() -> Outcome {
    let tenant = tenant()?;
    for version in OBJECT_RELEASES {
        let document = decode_of(version, "object-state.json", &tenant)?;
        assert_eq!(document.written_by, format!("cuenv {version}"), "{version}");
        assert_the_records(&document)?;

        let locked = decode_of(version, "object-state-locked.json", &tenant)?;
        assert_eq!(
            locked.lock.as_ref().ok_or_else(|| missing("lock"))?.holder,
            "ci@runner",
            "{version}"
        );
        assert_eq!(
            locked
                .last_writer
                .as_ref()
                .ok_or_else(|| missing("last writer"))?
                .instance,
            "services/shop:cuenv",
            "{version}"
        );
        assert_the_records(&locked)?;
    }
    Ok(())
}

fn object_store(server: &FakeS3, tenant: &TenantKey) -> Result<ObjectStateStore, Box<dyn Error>> {
    Ok(ObjectStateStore::try_new(ObjectStoreConfiguration {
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
        minimum_write_interval: None,
        probe_tenant: Some(tenant.clone()),
    })?)
}

/// The next run on a bucket a released version wrote reads the records,
/// takes the lock, writes a new record beside them and releases the lock.
#[tokio::test]
async fn a_bucket_written_by_a_released_version_takes_the_next_run() -> Outcome {
    let tenant = tenant()?;
    for version in OBJECT_RELEASES {
        let server = FakeS3::start().await?;
        let key = TenantPath::try_new(None, "cuenv", &tenant)?.state_key();
        server.put_object(
            "state",
            &key,
            std::fs::read(fixture_of(version, "object-state.json"))?,
        );
        let store = object_store(&server, &tenant)?;
        store.migrate().await?;

        let before = store.list(&tenant).await?;
        assert_eq!(before.len(), 2, "{version}");
        let lock = store.lock(&tenant, "after upgrade").await?;
        let mut added: ManagedResource = before[0].clone();
        added.address = ResourceAddress::new("random_pet", "added");
        store.put(&tenant, &lock, &added).await?;
        assert!(store.unlock(&tenant, &lock).await?);

        let after = store.list(&tenant).await?;
        assert_eq!(after.len(), 3, "{version}");
        let rewritten = server
            .object("state", &key)
            .ok_or_else(|| missing("rewritten document"))?;
        let path = TenantPath::try_new(None, "cuenv", &tenant)?;
        assert_eq!(
            StateDocument::decode(&rewritten, &path, "state.json")?
                .resources()?
                .len(),
            3
        );
    }
    Ok(())
}

#[test]
fn the_recovery_file_of_every_released_version_is_listed_with_its_record() -> Outcome {
    let tenant = tenant()?;
    for version in RECOVERY_RELEASES {
        let (_root, store) = install_recovery_file(version, &tenant)?;
        let pending = store.list(&tenant)?;
        assert_eq!(pending.len(), 1, "{version}");
        assert_eq!(
            pending[0].record.address.to_string(),
            "random_pet.mascot",
            "{version}"
        );
        assert_eq!(pending[0].record.state["id"], "gentle-otter", "{version}");
        assert_eq!(
            pending[0].record.private, b"opaque private bytes",
            "{version}"
        );
        assert!(store.has_pending(&tenant)?, "{version}");
    }
    Ok(())
}
