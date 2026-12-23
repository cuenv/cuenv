//! Every 1.x release reads the infrastructure state that 1.0 wrote.
//!
//! `tests/state-compat/1.0/` holds the files the 1.0 writers produce: the
//! object-storage state document (S3 and R2) and a recovery file of an
//! unrecorded change. They are committed bytes: do not regenerate them to make
//! a test pass. A change that stops one of them loading breaks the promise of
//! `docs/src/content/docs/reference/stability.md`. The SQL backends (Turso and
//! D1) keep the same promise through their numbered migrations, which
//! `state::sql` tests from every earlier schema version.

use std::error::Error;
use std::path::{Path, PathBuf};

use cuenv_infrastructure::TenantKey;
use cuenv_infrastructure::state::ResourceAddress;
use cuenv_infrastructure::state::object::document::StateDocument;
use cuenv_infrastructure::state::object::key::TenantPath;
use cuenv_infrastructure::unrecorded::UnrecordedStore;

type Outcome = Result<(), Box<dyn Error>>;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/state-compat/1.0")
        .join(name)
}

fn tenant() -> Result<TenantKey, Box<dyn Error>> {
    Ok(TenantKey::with_environment(
        "example.com/shop",
        "shop",
        "production",
    )?)
}

fn decode(name: &str, tenant: &TenantKey) -> Result<StateDocument, Box<dyn Error>> {
    let bytes = std::fs::read(fixture(name))?;
    let path = TenantPath::try_new(None, "cuenv", tenant)?;
    Ok(StateDocument::decode(&bytes, &path, "state.json")?)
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

#[test]
fn the_recovery_file_of_1_0_is_listed_with_its_record() -> Outcome {
    let tenant = tenant()?;
    let root = tempfile::tempdir()?;
    let store = UnrecordedStore::at(root.path().join("unrecorded"));
    let directory = store.tenant_directory(&tenant);
    std::fs::create_dir_all(&directory)?;
    // The store keeps these directories private to the user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for private in [store.root(), directory.as_path()] {
            std::fs::set_permissions(private, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    std::fs::copy(
        fixture("unrecorded-change.json"),
        directory.join("20261223T110535.406901086Z-5f0c5d3e8f1a4c539a3c0d6f7f7c2b11.json"),
    )?;

    let pending = store.list(&tenant)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].record.address.to_string(), "random_pet.mascot");
    assert_eq!(pending[0].record.state["id"], "gentle-otter");
    assert!(store.has_pending(&tenant)?);
    Ok(())
}
