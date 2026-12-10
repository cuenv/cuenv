//! Random provider lifecycle through the CLI, checked-out CUE example and Turso.
//!
//! Two tests run the CLI against a real provider and state server: the legacy
//! no-flag stack from the checked-out example, and a named `--env dev` stack
//! whose provider receives an `#ExecSecret` through `allowInfrastructure`.
//!
//! These tests are ignored because they need a real provider binary and state server:
//! ```text
//! CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER=/path/terraform-provider-random \
//! CUENV_INFRASTRUCTURE_TEST_SQLD=/path/sqld \
//! cuenv exec -- cargo test -p cuenv --test infrastructure_lifecycle -- --ignored
//! ```
//! Each test starts its own server. To use a database instead, set
//! `CUENV_INFRASTRUCTURE_TEST_TURSO_URL`, and `TURSO_AUTH_TOKEN` if it is
//! authenticated: every generated configuration passes it through as the state
//! token. Each run uses a unique project name and temporary configuration and
//! user directories.
//! Data source tests additionally use `CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use cuenv_infrastructure::{StateStore, TenantKey, TursoConfiguration, TursoStateStore};
use serde_json::Value;

#[path = "../../infrastructure/tests/support/sqld.rs"]
mod sqld;
use sqld::Database;

type TestResult<Success = ()> = Result<Success, Box<dyn Error>>;

const MODULE: &str = "github.com/cuenv/cuenv";
const PET_LENGTH: &str = "length:    2";
const SECRET_VARIABLE: &str = "DEPLOY_TOKEN";
const SECRET_VALUE: &str = "lifecycle-secret-4f9c2d71-never-printed";
const RECORDED_SECRET: &str = "recorded-secret";
const CACHE_TOKEN_VARIABLE: &str = "LIFECYCLE_CACHE_TOKEN";
const CACHE_TOKEN_VALUE: &str = "lifecycle-cache-token-7b1e90-never-passed";

fn write_executable(path: &Path, contents: &str) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, contents)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn copy_schema(source: &Path, destination: &Path) -> TestResult {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let destination = destination.join(entry.file_name());
        if path.is_dir() {
            copy_schema(&path, &destination)?;
        } else if path.extension().is_some_and(|extension| extension == "cue") {
            fs::copy(path, destination)?;
        }
    }
    Ok(())
}

struct Lifecycle {
    directory: tempfile::TempDir,
    configuration: String,
    authentication_token: Option<String>,
    /// Every byte the CLI wrote to stdout and stderr, for leak assertions.
    transcript: Mutex<String>,
}

enum OutputFormat {
    Json,
    Text,
}

struct Invocation<'invocation> {
    arguments: &'invocation [&'invocation str],
    environment: &'invocation [(&'invocation str, &'invocation str)],
    format: OutputFormat,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn moving_infrastructure_to_a_separate_package_preserves_state() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let store = TursoStateStore::try_new(backend.clone())?;
    let project = format!("separate-infrastructure-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let lifecycle = Lifecycle::new(&provider, &backend, &project)?;
    let created = lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(created["applied"]["create"], 3);
    let before = store.list(&tenant).await?;
    assert_eq!(before.len(), 3);

    let (project_cue, infrastructure_cue) = lifecycle
        .configuration
        .split_once("infrastructure: {")
        .ok_or("missing infrastructure declaration")?;
    fs::write(lifecycle.directory.path().join("env.cue"), project_cue)?;
    fs::create_dir(lifecycle.directory.path().join("infra"))?;
    fs::write(
        lifecycle.directory.path().join("infra/stack.cue"),
        format!(
            "package infrastructure\n\nimport \"github.com/cuenv/cuenv/schema\"\n\ninfrastructure: schema.#Infrastructure & {{{infrastructure_cue}"
        ),
    )?;
    fs::write(
        lifecycle.directory.path().join(".infrastructure.cue"),
        "package examples\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\nprojectPackage: \"examples\"\n",
    )?;

    let plan = lifecycle.run(&["plan"])?;
    assert_eq!(plan["summary"]["create"], 0);
    assert_eq!(plan["summary"]["delete"], 0);
    assert_eq!(store.list(&tenant).await?.len(), before.len());
    lifecycle.run(&["destroy", "--yes"])?;
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

/// A temporary project directory holding a copy of the schema and a CUE module.
fn prepare_directory() -> TestResult<tempfile::TempDir> {
    let directory = tempfile::Builder::new()
        .prefix("cuenv-infrastructure-lifecycle-")
        .tempdir()?;
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    copy_schema(&repository.join("schema"), &directory.path().join("schema"))?;
    fs::create_dir_all(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        format!("module: \"{MODULE}\"\nlanguage: version: \"v0.18.0\"\n"),
    )?;
    Ok(directory)
}

impl Lifecycle {
    fn new(provider: &Path, backend: &TursoConfiguration, project: &str) -> TestResult<Self> {
        let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let example =
            fs::read_to_string(repository.join("examples/infrastructure-random/env.cue"))?;
        let configuration = example
            .replace(
                "\"infrastructure-random\"",
                &serde_json::to_string(project)?,
            )
            .replace(
                "state: turso: url: \"http://127.0.0.1:8080\"",
                &format!(
                    "state: turso: {{url: {}, token: {{cuenvPassthrough: true, name: \"TURSO_AUTH_TOKEN\"}}}}",
                    serde_json::to_string(&backend.url)?
                ),
            )
            .replace(
                "version: \"3.9.1\"",
                &format!("path: {}", serde_json::to_string(provider)?),
            );
        assert!(
            configuration.contains(PET_LENGTH),
            "example pet length changed"
        );
        assert!(!configuration.contains("version: \"3.9.1\""));
        Self::from_configuration(prepare_directory()?, configuration, backend)
    }

    fn from_configuration(
        directory: tempfile::TempDir,
        configuration: String,
        backend: &TursoConfiguration,
    ) -> TestResult<Self> {
        fs::write(directory.path().join("env.cue"), &configuration)?;
        Ok(Self {
            directory,
            configuration,
            authentication_token: backend.authentication_token.clone(),
            transcript: Mutex::new(String::new()),
        })
    }

    /// A project whose `dev` infrastructure environment has a provider that
    /// records the secret it was given, and an `env.environment.dev` exec
    /// secret released to that provider by `allowInfrastructure`.
    ///
    /// The variable uses the bare `{value, policies}` form the documentation
    /// teaches, so this test also proves that form reaches a provider.
    fn with_environment_secret(
        provider: &Path,
        backend: &TursoConfiguration,
        project: &str,
    ) -> TestResult<Self> {
        let directory = prepare_directory()?;
        let secret_command = directory.path().join("secret.sh");
        write_executable(
            &secret_command,
            &format!("#!/bin/sh\nprintf '%s' '{SECRET_VALUE}'\n"),
        )?;
        // The wrapper records what the provider process was given, then becomes
        // the real provider so the plugin handshake is unchanged.
        let wrapper = directory.path().join("provider-wrapper.sh");
        write_executable(
            &wrapper,
            &format!(
                "#!/bin/sh\nprintf '%s' \"${{{SECRET_VARIABLE}-unset}}\" > '{}'\nexec '{}' \"$@\"\n",
                directory.path().join(RECORDED_SECRET).display(),
                provider.display(),
            ),
        )?;
        let configuration = format!(
            r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: {project}

env: environment: dev: {SECRET_VARIABLE}: {{
	value: schema.#ExecSecret & {{command: {command}}}
	policies: [{{allowInfrastructure: ["plan", "apply", "destroy"]}}]
}}

infrastructure: {{
	state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
	environments: dev: {{
		providers: random: {{source: "hashicorp/random", path: {wrapper}}}
		resources: pet: {{
			type: "random_pet"
			configuration: {{length: 2, separator: "-"}}
		}}
	}}
}}
"#,
            project = serde_json::to_string(project)?,
            command = serde_json::to_string(&secret_command)?,
            url = serde_json::to_string(&backend.url)?,
            wrapper = serde_json::to_string(&wrapper)?,
        );
        Self::from_configuration(directory, configuration, backend)
    }

    /// A project whose remote cache reads its credentials from
    /// `CACHE_TOKEN_VARIABLE`, with a provider that records what it was given
    /// for that variable.
    fn with_remote_cache(
        provider: &Path,
        backend: &TursoConfiguration,
        project: &str,
    ) -> TestResult<Self> {
        let directory = prepare_directory()?;
        let wrapper = directory.path().join("provider-wrapper.sh");
        write_executable(
            &wrapper,
            &format!(
                "#!/bin/sh\nprintf '%s' \"${{{CACHE_TOKEN_VARIABLE}-unset}}\" > '{}'\nexec '{}' \"$@\"\n",
                directory.path().join(RECORDED_SECRET).display(),
                provider.display(),
            ),
        )?;
        let configuration = format!(
            r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: {project}

cache: remote: {{
	endpoint: "grpcs://cache.example.com"
	auth: bearerTokenEnv: "{CACHE_TOKEN_VARIABLE}"
}}

infrastructure: {{
	state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
	providers: random: {{source: "hashicorp/random", path: {wrapper}}}
	resources: pet: {{
		type: "random_pet"
		configuration: {{length: 2, separator: "-"}}
	}}
}}
"#,
            project = serde_json::to_string(project)?,
            url = serde_json::to_string(&backend.url)?,
            wrapper = serde_json::to_string(&wrapper)?,
        );
        Self::from_configuration(directory, configuration, backend)
    }

    fn recorded_secret(&self) -> TestResult<String> {
        Ok(fs::read_to_string(
            self.directory.path().join(RECORDED_SECRET),
        )?)
    }

    /// Run the CLI and record everything it printed.
    fn execute(&self, arguments: &[&str], environment: &[(&str, &str)]) -> TestResult<Output> {
        self.execute_invocation(&Invocation {
            arguments,
            environment,
            format: OutputFormat::Json,
        })
    }

    fn execute_text(&self, arguments: &[&str]) -> TestResult<Output> {
        self.execute_invocation(&Invocation {
            arguments,
            environment: &[],
            format: OutputFormat::Text,
        })
    }

    fn execute_invocation(&self, invocation: &Invocation<'_>) -> TestResult<Output> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cuenv"));
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.directory.path().join(".runtime/home"))
            .env(
                "XDG_CACHE_HOME",
                self.directory.path().join(".runtime/cache"),
            )
            .env(
                "XDG_STATE_HOME",
                self.directory.path().join(".runtime/state"),
            )
            .env("XDG_DATA_HOME", self.directory.path().join(".runtime/data"))
            .current_dir(self.directory.path());
        if matches!(invocation.format, OutputFormat::Json) {
            command.arg("--json");
        }
        command
            .arg("infrastructure")
            .args(invocation.arguments)
            .args(["--package", "examples"]);
        if let Some(token) = &self.authentication_token {
            command.env("TURSO_AUTH_TOKEN", token);
        }
        command.envs(invocation.environment.iter().copied());
        // The CLI loads the platform's root certificates even for a plain-HTTP
        // state server; sandboxed builds provide them only through these variables.
        for variable in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
            if let Some(value) = std::env::var_os(variable) {
                command.env(variable, value);
            }
        }
        let output = command.output()?;
        {
            let mut transcript = self.transcript.lock().map_err(|_| "transcript poisoned")?;
            transcript.push_str(&String::from_utf8_lossy(&output.stdout));
            transcript.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        Ok(output)
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Value> {
        self.run_with_environment(arguments, &[])
    }

    /// Run the CLI with extra variables in its environment and expect success.
    fn run_with_environment(
        &self,
        arguments: &[&str],
        environment: &[(&str, &str)],
    ) -> TestResult<Value> {
        let output = self.execute(arguments, environment)?;
        assert!(
            output.status.success(),
            "cuenv infrastructure {} exited {}: {}{}",
            arguments.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        // Parsing the complete stdout also rejects extra JSON documents or logs.
        let envelope: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(envelope["status"], "ok");
        Ok(envelope["data"].clone())
    }

    /// Run a command that must be refused as a configuration error (exit code
    /// 2) and return everything it printed.
    fn refused(&self, arguments: &[&str]) -> TestResult<String> {
        let output = self.execute(arguments, &[])?;
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.status.code(),
            Some(2),
            "cuenv infrastructure {} was not refused: {printed}",
            arguments.join(" "),
        );
        Ok(printed)
    }

    fn transcript(&self) -> TestResult<String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript poisoned")?
            .clone())
    }

    fn edit_pet(&self) -> TestResult {
        fs::write(
            self.directory.path().join("env.cue"),
            self.configuration.replace(PET_LENGTH, "length:    3"),
        )?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn random_provider_create_edit_destroy_stack() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let store = TursoStateStore::try_new(backend.clone())?;
    let project = format!("random-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let lifecycle = Lifecycle::new(&provider, &backend, &project)?;

    let plan = lifecycle.run(&["plan"])?;
    assert_eq!(plan["summary"]["create"], 3);
    assert!(
        store.list(&tenant).await?.is_empty(),
        "plan wrote resources"
    );
    assert!(
        store.last_writer(&tenant).await?.is_none(),
        "plan recorded a last writer"
    );

    let created = lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(created["applied"]["create"], 3);
    assert_eq!(
        lifecycle.run(&["state", "list"])?["resources"]
            .as_array()
            .ok_or("no resources")?
            .len(),
        3
    );
    let initial = store.list(&tenant).await?;
    assert_eq!(initial.len(), 3);
    assert!(
        initial
            .iter()
            .all(|resource| resource.provider_source == "registry.terraform.io/hashicorp/random")
    );
    let pet = initial
        .iter()
        .find(|resource| resource.address.to_string() == "random_pet.pet")
        .ok_or("pet was not recorded")?;
    let identifier = pet.state["id"].as_str().ok_or("pet has no identifier")?;
    assert_eq!(pet.state["length"], 2);
    assert_eq!(identifier.split('-').count(), 2);
    let port = |resources: &[cuenv_infrastructure::ManagedResource]| {
        resources
            .iter()
            .find(|resource| resource.address.to_string() == "random_integer.port")
            .map(|resource| resource.state["keepers"]["pet"].clone())
    };
    // The port's keeper is computed from the pet's name with #Format.
    assert_eq!(
        port(&initial),
        Some(serde_json::json!(format!("rotate-with-{identifier}")))
    );
    assert!(store.current_lock(&tenant).await?.is_none());

    let unchanged = lifecycle.run(&["apply", "--yes"])?;
    assert!(unchanged["applied"].is_null(), "unchanged stack had work");
    assert_eq!(unchanged["summary"]["unchanged"], 3);
    assert!(
        store.list(&tenant).await? == initial,
        "no-op apply changed state"
    );

    // Edit the actual CUE input: Random requires replacing a pet when length
    // changes, and the port's keeper reads the pet's name, so it follows.
    lifecycle.edit_pet()?;
    let edit = lifecycle.run(&["plan"])?;
    assert_eq!(edit["summary"]["replace"], 2);
    assert_eq!(edit["summary"]["unchanged"], 1);
    assert!(
        store.list(&tenant).await? == initial,
        "plan changed stored state"
    );
    let edited = lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(edited["applied"]["replace"], 2);
    let updated = store.list(&tenant).await?;
    assert_eq!(updated.len(), 3);
    let pet = updated
        .iter()
        .find(|resource| resource.address.to_string() == "random_pet.pet")
        .ok_or("edited pet was not recorded")?;
    let updated_identifier = pet.state["id"]
        .as_str()
        .ok_or("edited pet has no identifier")?;
    assert_eq!(pet.state["length"], 3);
    assert_eq!(updated_identifier.split('-').count(), 3);
    assert_ne!(updated_identifier, identifier);
    assert_eq!(
        port(&updated),
        Some(serde_json::json!(format!(
            "rotate-with-{updated_identifier}"
        )))
    );
    for original in initial
        .iter()
        .filter(|resource| !["pet", "port"].contains(&resource.address.name.as_str()))
    {
        assert!(
            updated.iter().any(|resource| resource == original),
            "pet replacement changed {}",
            original.address,
        );
    }
    assert!(store.current_lock(&tenant).await?.is_none());

    let destroyed = lifecycle.run(&["destroy", "--yes"])?;
    assert_eq!(destroyed["applied"]["delete"], 3);
    assert_eq!(
        lifecycle.run(&["state", "list"])?["resources"],
        serde_json::json!([])
    );
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(store.current_lock(&tenant).await?.is_none());
    let destroyed_again = lifecycle.run(&["destroy", "--yes"])?;
    assert!(destroyed_again["applied"].is_null());
    Ok(())
}

/// `--env dev` with an `env.environment.dev` exec secret consumed by the
/// provider: the secret reaches the provider process, is never printed or
/// stored, and the named environment applies and destroys independently.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn named_environment_passes_an_exec_secret_to_the_provider() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let store = TursoStateStore::try_new(backend.clone())?;
    // The shared database may be fresh, or another test may be migrating it
    // through version 1 right now: read only once it is current.
    store.migrate().await?;
    let project = format!("random-secret-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::with_environment(MODULE, &project, "dev")?;
    // A fresh project name means the no-flag namespace holds no rows to migrate.
    let legacy = TenantKey::try_new(MODULE, &project)?;
    assert_eq!(
        store.list(&legacy).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    let lifecycle = Lifecycle::with_environment_secret(&provider, &backend, &project)?;

    let plan = lifecycle.run(&["plan", "--env", "dev"])?;
    assert_eq!(plan["summary"]["create"], 1);
    assert!(
        store.list(&tenant).await?.is_empty(),
        "plan wrote resources"
    );

    let created = lifecycle.run(&["apply", "--env", "dev", "--yes"])?;
    assert_eq!(created["applied"]["create"], 1);
    assert_eq!(
        lifecycle.recorded_secret()?,
        SECRET_VALUE,
        "the provider did not receive the authorised secret"
    );
    let recorded = store.list(&tenant).await?;
    assert_eq!(recorded.len(), 1);
    assert!(
        store.list(&legacy).await?.is_empty(),
        "the named environment wrote to the no-flag namespace"
    );
    assert!(
        !serde_json::to_string(&recorded.iter().map(|row| &row.state).collect::<Vec<_>>())?
            .contains(SECRET_VALUE),
        "the secret was stored in state"
    );
    assert!(store.current_lock(&tenant).await?.is_none());

    let destroyed = lifecycle.run(&["destroy", "--env", "dev", "--yes"])?;
    assert_eq!(destroyed["applied"]["delete"], 1);
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(store.current_lock(&tenant).await?.is_none());

    let transcript = lifecycle.transcript()?;
    assert!(
        !transcript.is_empty(),
        "the transcript recorded no CLI output"
    );
    assert!(
        !transcript.contains(SECRET_VALUE),
        "the secret appeared in CLI output"
    );
    Ok(())
}

/// Where `random_pet.pet` is declared.
#[derive(Debug, Clone, Copy)]
enum PetDeclaration {
    /// In the `dev` environment only.
    InEnvironment,
    /// At the top level, while `dev` declares another resource.
    AtTopLevel,
}

/// One project of the identity conflict test.
struct ConflictProject<'project> {
    provider: &'project Path,
    backend: &'project TursoConfiguration,
    name: &'project str,
}

impl ConflictProject<'_> {
    /// The configuration at the two stages of moving a resource from an
    /// environment to the top level.
    fn configuration(&self, pet: PetDeclaration) -> TestResult<String> {
        let provider_block = format!(
            "providers: random: {{source: \"hashicorp/random\", path: {}}}",
            serde_json::to_string(self.provider)?
        );
        let pet_resource =
            "pet: {type: \"random_pet\", configuration: {length: 2, separator: \"-\"}}";
        let (top_level, environment_resource) = match pet {
            PetDeclaration::AtTopLevel => (
                format!("{provider_block}\n\tresources: {pet_resource}"),
                "identifier: {type: \"random_id\", configuration: byte_length: 4}",
            ),
            PetDeclaration::InEnvironment => (String::new(), pet_resource),
        };
        Ok(format!(
            r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: {project}

infrastructure: {{
	state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
	{top_level}
	environments: dev: {{
		{provider_block}
		resources: {environment_resource}
	}}
}}
"#,
            project = serde_json::to_string(self.name)?,
            url = serde_json::to_string(&self.backend.url)?,
        ))
    }
}

/// A run without `--env` must not create an address a declared environment
/// already records: both identities would manage one real object, and a later
/// `destroy --env dev` would delete what the top-level configuration manages.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn a_run_without_env_cannot_claim_what_an_environment_records() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let store = TursoStateStore::try_new(backend.clone())?;
    let project = format!("random-identity-{}", uuid::Uuid::new_v4());
    let unselected = TenantKey::try_new(MODULE, &project)?;
    let dev = TenantKey::with_environment(MODULE, &project, "dev")?;
    let conflict = ConflictProject {
        provider: &provider,
        backend: &backend,
        name: &project,
    };
    let lifecycle = Lifecycle::from_configuration(
        prepare_directory()?,
        conflict.configuration(PetDeclaration::InEnvironment)?,
        &backend,
    )?;
    let created = lifecycle.run(&["apply", "--env", "dev", "--yes"])?;
    assert_eq!(created["applied"]["create"], 1);

    // The pet moves to the top level; `dev` keeps declaring something else.
    fs::write(
        lifecycle.directory.path().join("env.cue"),
        conflict.configuration(PetDeclaration::AtTopLevel)?,
    )?;
    // A plan only warns.
    lifecycle.run(&["plan"])?;
    let printed = lifecycle.refused(&["apply", "--yes"])?;
    assert!(printed.contains("random_pet.pet"), "{printed}");
    assert!(printed.contains("'dev'"), "{printed}");
    assert!(printed.contains("--allow-separate-state"), "{printed}");
    assert!(
        store.list(&unselected).await?.is_empty(),
        "the refused run recorded resources"
    );
    assert_eq!(store.list(&dev).await?.len(), 1);

    // The override creates separate objects, and each identity can then be
    // destroyed on its own.
    let separate = lifecycle.run(&["apply", "--yes", "--allow-separate-state"])?;
    assert_eq!(separate["applied"]["create"], 1);
    assert_eq!(store.list(&unselected).await?.len(), 1);
    lifecycle.run(&["destroy", "--yes"])?;
    lifecycle.run(&["destroy", "--env", "dev", "--yes"])?;
    assert_eq!(
        store.list(&unselected).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert_eq!(
        store.list(&dev).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

/// The variable the project's `cache.remote.auth` names holds the remote
/// cache's credential: a provider (which inherits the rest of the environment)
/// must not receive it, and no output may contain it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn the_remote_cache_credential_never_reaches_a_provider() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let project = format!("random-cache-token-{}", uuid::Uuid::new_v4());
    let lifecycle = Lifecycle::with_remote_cache(&provider, &backend, &project)?;
    let environment = [(CACHE_TOKEN_VARIABLE, CACHE_TOKEN_VALUE)];

    let created = lifecycle.run_with_environment(&["apply", "--yes"], &environment)?;
    assert_eq!(created["applied"]["create"], 1);
    assert_eq!(
        lifecycle.recorded_secret()?,
        "unset",
        "the provider received the remote cache credential"
    );
    lifecycle.run_with_environment(&["destroy", "--yes"], &environment)?;
    assert!(
        !lifecycle.transcript()?.contains(CACHE_TOKEN_VALUE),
        "the remote cache credential appeared in CLI output"
    );
    Ok(())
}

/// A project moved to another directory keeps its state: the key has no
/// directory, and the last writer is information only.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn a_moved_project_keeps_its_state() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let project = format!("random-owner-{}", uuid::Uuid::new_v4());
    let directory = prepare_directory()?;
    let marker = directory.path().join("secret-ran");
    let secret = directory.path().join("secret.sh");
    write_executable(
        &secret,
        &format!(
            "#!/bin/sh\ntouch '{}'\nprintf '%s' value\n",
            marker.display()
        ),
    )?;
    let configuration = format!(
        r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: {project}

env: SOME_TOKEN: schema.#ExecSecret & {{command: {secret}}}

infrastructure: {{
	state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
	providers: random: {{source: "hashicorp/random", path: {provider}}}
	resources: pet: {{type: "random_pet", configuration: {{length: 2, separator: "-"}}}}
}}
"#,
        project = serde_json::to_string(&project)?,
        secret = serde_json::to_string(&secret)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
    );
    let root = directory.path().to_path_buf();
    let lifecycle = Lifecycle::from_configuration(directory, configuration.clone(), &backend)?;

    lifecycle.run(&["apply", "--yes"])?;
    assert!(marker.exists(), "the project's secret did not run");

    // The project moves to another directory under the same name: it keeps
    // its state, plans no change, and becomes the last writer.
    fs::create_dir_all(root.join("moved"))?;
    fs::write(root.join("moved/env.cue"), &configuration)?;
    fs::remove_file(root.join("env.cue"))?;
    let moved = lifecycle.run(&["apply", "--yes", "-p", "moved"])?;
    assert!(moved["applied"].is_null(), "{moved}");
    let store = TursoStateStore::try_new(backend.clone())?;
    let tenant = TenantKey::try_new(MODULE, &project)?;
    assert_eq!(
        store
            .last_writer(&tenant)
            .await?
            .ok_or("no last writer")?
            .instance
            .as_str(),
        "moved:examples"
    );
    lifecycle.run(&["destroy", "--yes", "-p", "moved"])?;
    Ok(())
}

/// A provider release to put into the plugin cache.
struct CachedRelease<'release> {
    /// The plugin cache directory.
    cache: &'release Path,
    /// The executable to cache.
    provider: &'release Path,
    source: &'release cuenv_infrastructure::registry::ProviderSource,
    version: &'release str,
}

impl CachedRelease<'_> {
    /// Anchor the executable to an archive and return the archive's SHA-256
    /// (hex) for the lockfile.
    fn install(&self) -> TestResult<String> {
        use cuenv_infrastructure::registry::ProviderInstaller;
        use sha2::{Digest, Sha256};

        let installation = ProviderInstaller::try_new(self.cache.to_path_buf())?
            .install_directory(self.source, self.version)?;
        fs::create_dir_all(&installation)?;
        let binary = installation.join("terraform-provider-fake");
        fs::copy(self.provider, &binary)?;
        let binary_digest = hex::encode(Sha256::digest(fs::read(&binary)?));
        // A pinned install is anchored to the archive it came from, kept
        // beside it: the archive must hash to the pin and hold the same
        // executable.
        let archive = installation.join(".cuenv-provider-archive.zip");
        {
            let mut writer = zip::ZipWriter::new(fs::File::create(&archive)?);
            writer.start_file(
                "terraform-provider-fake",
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )?;
            std::io::Write::write_all(&mut writer, &fs::read(&binary)?)?;
            writer.finish()?;
        }
        let archive_digest = hex::encode(Sha256::digest(fs::read(&archive)?));
        fs::write(
            installation.join(".cuenv-provider.json"),
            serde_json::to_vec(&serde_json::json!({
                "filename": "terraform-provider-fake",
                "sha256": binary_digest,
                "archive_sha256": archive_digest,
                "source": self.source.to_string(),
                "version": self.version,
            }))?,
        )?;
        Ok(archive_digest)
    }
}

/// Init restores locked types from a verified local provider cache without
/// evaluating the project, and re-pins a schema digest that only cuenv's own
/// digesting changed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider; see module documentation"]
async fn infrastructure_init_restores_locked_types_from_cached_provider() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let directory = prepare_directory()?;
    // An unresolvable project ensures init never attempts project evaluation.
    fs::write(
        directory.path().join("env.cue"),
        "package cuenv\nimport missing \"example.invalid/test/fake/resources/fake_plain\"\nname: missing.name\n",
    )?;
    let source = ProviderSource::parse("example.invalid/test/fake")?;
    let version = "1.2.3";
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let expected = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version,
        },
    )?;
    let cache = directory.path().join("provider-cache");
    let archive_digest = CachedRelease {
        cache: &cache,
        provider: &provider,
        source: &source,
        version,
    }
    .install()?;
    let platform = cuenv_infrastructure::registry::current_platform()?.to_string();
    let lockfile = |schema_digest: &str| {
        format!(
            "version = 6\n[infrastructure_providers.\"{source}\"]\nversion = \"{version}\"\nschema_digest = \"{schema_digest}\"\n[infrastructure_providers.\"{source}\".platforms]\n{platform} = \"sha256:{archive_digest}\"\n"
        )
    };
    let lock = lockfile(&expected.schema_digest);
    fs::write(directory.path().join("cuenv.lock"), &lock)?;
    let init = || -> Result<Output, std::io::Error> {
        Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .current_dir(directory.path())
            .env("TF_PLUGIN_CACHE_DIR", &cache)
            .args(["infra", "init"])
            .output()
    };

    let restored = init()?;
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        lock
    );
    for (relative, content) in &expected.files {
        assert_eq!(
            fs::read_to_string(directory.path().join(&expected.directory).join(relative))?,
            *content
        );
    }
    let ignore = fs::read_to_string(directory.path().join(".gitignore"))?;
    let repeated = init()?;
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    assert!(String::from_utf8_lossy(&repeated.stdout).contains("up to date"));
    assert_eq!(
        fs::read_to_string(directory.path().join(".gitignore"))?,
        ignore
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        lock
    );

    // The pinned archive is unchanged, so a different digest means cuenv now
    // digests the schema differently. A check refuses it and a dry run reports
    // it, both leaving the pin alone; init re-pins it and says so.
    let stale_lock = lockfile(&format!("sha256:{}", "b".repeat(64)));
    fs::write(directory.path().join("cuenv.lock"), &stale_lock)?;
    let sync = |flag: &str| -> Result<Output, std::io::Error> {
        Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .current_dir(directory.path())
            .env("TF_PLUGIN_CACHE_DIR", &cache)
            .args(["sync", "infrastructure", flag])
            .output()
    };
    let checked = sync("--check")?;
    assert!(!checked.status.success());
    assert!(String::from_utf8_lossy(&checked.stderr).contains("schema digest"));
    let dry_run = sync("--dry-run")?;
    assert!(
        dry_run.status.success(),
        "{}",
        String::from_utf8_lossy(&dry_run.stderr)
    );
    assert!(String::from_utf8_lossy(&dry_run.stdout).contains("Would re-pin"));
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        stale_lock
    );
    let repinned = init()?;
    assert!(
        repinned.status.success(),
        "{}",
        String::from_utf8_lossy(&repinned.stderr)
    );
    assert!(String::from_utf8_lossy(&repinned.stdout).contains("re-pinned in cuenv.lock"));
    // The lockfile is rewritten in its canonical layout; only the digest changed.
    let rewritten = fs::read_to_string(directory.path().join("cuenv.lock"))?;
    for line in [
        format!("schema_digest = \"{}\"", expected.schema_digest),
        format!("version = \"{version}\""),
        format!("{platform} = \"sha256:{archive_digest}\""),
    ] {
        assert!(
            rewritten.contains(&line),
            "{line} is missing from:\n{rewritten}"
        );
    }
    assert!(!rewritten.contains(&"b".repeat(64)), "{rewritten}");
    for (relative, content) in &expected.files {
        assert_eq!(
            fs::read_to_string(directory.path().join(&expected.directory).join(relative))?,
            *content
        );
    }
    Ok(())
}

/// One pinned provider that cannot be installed must not stop the others'
/// types from being written, or every later sync step fails on imports the
/// first never wrote; the failure is reported once, naming the provider.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider; see module documentation"]
async fn sync_infrastructure_generates_the_other_providers_after_one_fails() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let directory = prepare_directory()?;
    fs::write(
        directory.path().join("env.cue"),
        "package cuenv\nname: \"x\"\n",
    )?;
    let broken = ProviderSource::parse("example.invalid/test/aaa-broken")?;
    let working = ProviderSource::parse("example.invalid/test/fake")?;
    let version = "1.2.3";
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let expected = cue_types::render(
        &schema,
        ProviderRelease {
            source: &working,
            version,
        },
    )?;
    let cache = directory.path().join("provider-cache");
    let archive_digest = CachedRelease {
        cache: &cache,
        provider: &provider,
        source: &working,
        version,
    }
    .install()?;
    let platform = cuenv_infrastructure::registry::current_platform()?.to_string();
    // Sorts first, and is not published for this platform.
    fs::write(
        directory.path().join("cuenv.lock"),
        format!(
            "version = 6\n[infrastructure_providers.\"{broken}\"]\nversion = \"{version}\"\nschema_digest = \"{digest}\"\n[infrastructure_providers.\"{broken}\".platforms]\nplan9_amd64 = \"sha256:{archive_digest}\"\n[infrastructure_providers.\"{working}\"]\nversion = \"{version}\"\nschema_digest = \"{schema}\"\n[infrastructure_providers.\"{working}\".platforms]\n{platform} = \"sha256:{archive_digest}\"\n",
            digest = "sha256:".to_string() + &"a".repeat(64),
            schema = expected.schema_digest,
        ),
    )?;

    let output = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(directory.path())
        .env("TF_PLUGIN_CACHE_DIR", &cache)
        .args(["sync", "infrastructure"])
        .output()?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("aaa-broken"), "{stderr}");
    assert_eq!(stderr.matches("aaa-broken").count(), 1, "{stderr}");
    for (relative, content) in &expected.files {
        assert_eq!(
            fs::read_to_string(directory.path().join(&expected.directory).join(relative))?,
            *content,
            "{stderr}"
        );
    }
    Ok(())
}

/// `cue.mod/gen` is gitignored and follows `cuenv.lock`, so a fresh clone has
/// none. An infrastructure command regenerates it before evaluating, without
/// touching the lock, instead of failing on the first import. The state server
/// is unreachable on purpose: the run gets past evaluation, which is all that
/// needs the types.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider; see module documentation"]
async fn plan_regenerates_missing_provider_types_before_evaluating() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let directory = prepare_directory()?;
    let source = ProviderSource::parse("registry.terraform.io/test/fake")?;
    let version = "1.2.3";
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let expected = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version,
        },
    )?;
    let cache = directory.path().join("provider-cache");
    let archive_digest = CachedRelease {
        cache: &cache,
        provider: &provider,
        source: &source,
        version,
    }
    .install()?;
    let platform = cuenv_infrastructure::registry::current_platform()?.to_string();
    let lock = format!(
        "version = 6\n[infrastructure_providers.\"{source}\"]\nversion = \"{version}\"\nschema_digest = \"{digest}\"\n[infrastructure_providers.\"{source}\".platforms]\n{platform} = \"sha256:{archive_digest}\"\n",
        digest = expected.schema_digest
    );
    fs::write(directory.path().join("cuenv.lock"), &lock)?;
    fs::write(
        directory.path().join("env.cue"),
        format!(
            r#"package cuenv
import (
 "github.com/cuenv/cuenv/schema"
 "registry.terraform.io/test/fake:fake_provider"
 "registry.terraform.io/test/fake/resources/fake_token_source"
)
schema.#Project
name: "regenerated-types"
infrastructure: {{
 state: turso: {{url: "http://127.0.0.1:1", token: "unused"}}
 providers: fake: {{
  source: "registry.terraform.io/test/fake"
  version: "{version}"
  configuration: fake_provider.#Configuration & {{directory: "/tmp/unused"}}
 }}
 resources: producer: fake_token_source.#Resource & {{configuration: name: "first"}}
}}
"#
        ),
    )?;
    assert!(!directory.path().join(&expected.directory).exists());

    let output = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(directory.path())
        .env("TF_PLUGIN_CACHE_DIR", &cache)
        .env_remove("CI")
        .env_remove("CUENV_AUTOSYNC")
        .args(["infrastructure", "plan"])
        .output()?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    for (relative, content) in &expected.files {
        assert_eq!(
            fs::read_to_string(directory.path().join(&expected.directory).join(relative))?,
            *content,
            "{stderr}"
        );
    }
    assert!(!stderr.contains("cannot find package"), "{stderr}");
    assert!(!stderr.contains("could not be evaluated"), "{stderr}");
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        lock
    );

    // Where automatic sync is off the command says how to generate them.
    fs::remove_dir_all(directory.path().join("cue.mod/gen"))?;
    let refused = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(directory.path())
        .env("TF_PLUGIN_CACHE_DIR", &cache)
        .env("CUENV_AUTOSYNC", "0")
        .args(["infrastructure", "plan"])
        .output()?;
    let refused = String::from_utf8_lossy(&refused.stderr);
    assert!(refused.contains("cuenv sync infrastructure"), "{refused}");
    assert!(!directory.path().join(&expected.directory).exists());
    Ok(())
}

/// A lockfile whose pins already follow the current digest contract is raised
/// to format version 6 by `cuenv sync`, which older releases then refuse
/// instead of re-pinning; `--check` fails naming it and `--dry-run` leaves it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider; see module documentation"]
async fn sync_infrastructure_raises_a_current_version_five_lock() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let directory = prepare_directory()?;
    fs::write(
        directory.path().join("env.cue"),
        "package cuenv\nname: \"x\"\n",
    )?;
    let source = ProviderSource::parse("example.invalid/test/fake")?;
    let version = "1.2.3";
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let expected = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version,
        },
    )?;
    let cache = directory.path().join("provider-cache");
    let archive_digest = CachedRelease {
        cache: &cache,
        provider: &provider,
        source: &source,
        version,
    }
    .install()?;
    let platform = cuenv_infrastructure::registry::current_platform()?.to_string();
    let lockfile = |format: u32| {
        format!(
            "version = {format}\n[infrastructure_providers.\"{source}\"]\nversion = \"{version}\"\nschema_digest = \"{digest}\"\n[infrastructure_providers.\"{source}\".platforms]\n{platform} = \"sha256:{archive_digest}\"\n",
            digest = expected.schema_digest
        )
    };
    let older = lockfile(5);
    fs::write(directory.path().join("cuenv.lock"), &older)?;
    let sync = |flag: &str| -> Result<Output, std::io::Error> {
        Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .current_dir(directory.path())
            .env("TF_PLUGIN_CACHE_DIR", &cache)
            .args(["sync", "infrastructure", flag])
            .output()
    };

    let dry_run = sync("--dry-run")?;
    assert!(String::from_utf8_lossy(&dry_run.stdout).contains("Would raise cuenv.lock"));
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        older
    );
    let checked = sync("--check")?;
    assert!(!checked.status.success());
    assert!(String::from_utf8_lossy(&checked.stderr).contains("format version 5 -> 6"));
    assert_eq!(
        fs::read_to_string(directory.path().join("cuenv.lock"))?,
        older
    );

    Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(directory.path())
        .env("TF_PLUGIN_CACHE_DIR", &cache)
        .args(["sync", "infrastructure"])
        .output()?;
    let raised = fs::read_to_string(directory.path().join("cuenv.lock"))?;
    assert!(raised.starts_with("version = 6"), "{raised}");
    assert!(raised.contains(&expected.schema_digest), "{raised}");
    Ok(())
}

/// Typed configuration end to end: CUE types generated from the provider
/// binary into the module's `cue.mod/gen` type the project and a typed plan
/// runs; a misspelled argument fails evaluation before any provider starts,
/// and a `schemaDigest` that is not the provider's is refused.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn generated_provider_types_type_the_project() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("hashicorp/random")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }

    // A local provider `path` keeps the run offline, so the provider block
    // is typed with `#Configuration` rather than declared by `#Provider`
    // (which pins a registry version).
    let configuration = |pet: &str, digest: &str| -> TestResult<String> {
        Ok(format!(
            r#"package examples

import (
	"github.com/cuenv/cuenv/schema"
	"registry.terraform.io/hashicorp/random:random_provider"
	"registry.terraform.io/hashicorp/random/resources/random_password"
	"registry.terraform.io/hashicorp/random/resources/random_pet"
)

schema.#Project

name: {project}

infrastructure: {{
	state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
	providers: random: {{
		source:        "hashicorp/random"
		path:          {provider}
		schemaDigest:  {digest}
		configuration: random_provider.#Configuration
	}}
	resources: {{
		pet: random_pet.#Resource & {{configuration: {{{pet}, separator: "-"}}}}
		consumer: random_pet.#Resource & {{configuration: {{length: 1, prefix: infrastructure.resources.pet.outputs.id}}}}
		password: random_password.#Resource & {{
			dependsOn: ["pet"]
			configuration: {{length: 16, special: false}}
		}}
	}}
}}
"#,
            project = serde_json::to_string(&format!("typed-{}", uuid::Uuid::new_v4()))?,
            url = serde_json::to_string(&backend.url)?,
            provider = serde_json::to_string(&provider)?,
            digest = serde_json::to_string(digest)?,
        ))
    };

    let lifecycle = Lifecycle::from_configuration(
        directory,
        configuration("length: 2", &types.schema_digest)?,
        &backend,
    )?;
    let plan = lifecycle.run(&["plan"])?;
    assert_eq!(plan["summary"]["create"], 3);

    let env_cue = lifecycle.directory.path().join("env.cue");
    fs::write(&env_cue, configuration("lenght: 2", &types.schema_digest)?)?;
    let output = lifecycle.execute(&["plan"], &[])?;
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(3), "{printed}");
    assert!(
        printed.contains("CUE infrastructure configuration could not be evaluated"),
        "{printed}"
    );
    assert!(!printed.contains("lenght"), "{printed}");

    let stale = format!("sha256:{}", "0".repeat(64));
    fs::write(&env_cue, configuration("length: 2", &stale)?)?;
    let refused = lifecycle.refused(&["plan"])?;
    assert!(refused.contains("were generated from schema"), "{refused}");
    Ok(())
}

/// Native selectors resolve to provider inputs, infer dependencies and produce
/// a subsequent no-op plan. An untyped source declaration that promises the
/// wrong primitive type is rejected against the live provider schema.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a real Random provider and Turso/sqld; see module documentation"]
async fn native_output_selectors_resolve_and_infer_dependencies() -> TestResult {
    let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_RANDOM_PROVIDER")?)
        .canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let project = format!("native-output-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import "github.com/cuenv/cuenv/schema"
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: random: {{source: "hashicorp/random", path: {provider}}}
 resources: {{
  primary: {{type: "random_pet", outputs: id: type: "string", configuration: {{length: 1}}}}
  consumer: {{type: "random_pet", configuration: {{length: 1, prefix: infrastructure.resources.primary.outputs.id}}}}
 }}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
    );
    let lifecycle =
        Lifecycle::from_configuration(prepare_directory()?, configuration.clone(), &backend)?;
    let initial = lifecycle.run(&["plan"])?;
    assert_eq!(initial["summary"]["create"], 2);
    let created = lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(created["applied"]["create"], 2);
    let rows = store.list(&tenant).await?;
    let primary = rows
        .iter()
        .find(|row| row.address.name == "primary")
        .ok_or("primary missing")?;
    let consumer = rows
        .iter()
        .find(|row| row.address.name == "consumer")
        .ok_or("consumer missing")?;
    assert_eq!(consumer.state["prefix"], primary.state["id"]);
    assert_eq!(consumer.dependencies, ["random_pet.primary"]);
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 2);

    fs::write(
        lifecycle.directory.path().join("env.cue"),
        configuration.replace(
            "outputs: id: type: \"string\"",
            "outputs: id: type: \"number\"",
        ),
    )?;
    let refused = lifecycle.refused(&["plan"])?;
    assert!(
        refused.contains("native CUE output declaration type does not match the provider schema"),
        "{refused}"
    );
    assert_eq!(store.list(&tenant).await?, rows);
    fs::write(lifecycle.directory.path().join("env.cue"), configuration)?;
    lifecycle.run(&["destroy", "--yes"])?;
    Ok(())
}

/// Native selectors reach generated nested sensitive attributes through the CLI.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_nested_token_references_plan_and_apply_through_cli() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/test/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    let project = format!("nested-token-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/test/fake:fake_provider"
 "example.com/test/fake/resources/fake_token_source"
 "example.com/test/fake/resources/fake_token_consumer"
)
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/test/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 resources: {{
  producer: fake_token_source.#Resource & {{configuration: name: "first"}}
  native: fake_token_consumer.#Resource & {{configuration: config: {{
   label: "native"
   token: infrastructure.resources.producer.outputs.token
  }}}}
  second_native: fake_token_consumer.#Resource & {{configuration: config: {{
   label: "second"
   token: infrastructure.resources.producer.outputs.token
  }}}}
 }}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let preview = lifecycle.execute_text(&["plan"])?;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_text.contains("config.token = (sensitive)"),
        "{preview_text}"
    );
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 3);
    let rows = store.list(&tenant).await?;
    let producer = rows
        .iter()
        .find(|row| row.address.name == "producer")
        .ok_or("producer missing")?;
    let token = producer.state["token"].as_str().ok_or("token missing")?;
    for name in ["native", "second_native"] {
        let consumer = rows
            .iter()
            .find(|row| row.address.name == name)
            .ok_or("consumer missing")?;
        assert_eq!(consumer.state["config"]["token"], token);
        assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
        assert_eq!(consumer.sensitive_attributes, ["config"]);
    }
    assert!(!lifecycle.transcript()?.contains(token));
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    let source_create = journal
        .find("token_source: Create")
        .ok_or("producer was not created")?;
    let sink_create = journal
        .find("token_consumer: Create")
        .ok_or("consumer was not created")?;
    assert!(source_create < sink_create);
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 3);
    lifecycle.run(&["destroy", "--yes"])?;
    Ok(())
}

/// A `#Secret` at a generated string argument reaches the provider through
/// the CLI: resolved by its own resolver, masked in the plan, recorded as
/// sensitive, never printed, and not resolved by `destroy`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_arguments_take_a_secret_through_cli() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    const ARGUMENT_SECRET: &str = "argument-secret-3e8a51-never-printed";
    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/test/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    // The resolver counts its runs, so the test can tell which commands used it.
    let secret_command = directory.path().join("argument-secret.sh");
    let runs = directory.path().join("argument-secret.runs");
    write_executable(
        &secret_command,
        &format!(
            "#!/bin/sh\necho run >> {}\nprintf '%s' '{ARGUMENT_SECRET}'\n",
            serde_json::to_string(&runs)?
        ),
    )?;
    let runs_so_far = || fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
    let project = format!("argument-secret-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/test/fake:fake_provider"
 "example.com/test/fake/resources/fake_token_consumer"
)
schema.#Project
name: {project}
let rootToken = schema.#ExecSecret & {{command: {command}}}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/test/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 resources: {{
  first: fake_token_consumer.#Resource & {{configuration: config: {{
   label: "first"
   token: rootToken
  }}}}
  second: fake_token_consumer.#Resource & {{configuration: config: {{
   label: "second"
   token: rootToken
  }}}}
 }}
}}
"#,
        project = serde_json::to_string(&project)?,
        command = serde_json::to_string(&secret_command)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let preview = lifecycle.execute_text(&["plan"])?;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_text.contains("+ config = (sensitive)"),
        "{preview_text}"
    );
    // Two arguments name the same secret: one run of its resolver.
    assert_eq!(runs_so_far(), 1);

    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 2);
    for row in store.list(&tenant).await? {
        assert_eq!(row.state["config"]["token"], ARGUMENT_SECRET);
        assert_eq!(row.sensitive_attributes, ["config"]);
    }
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 2);
    let before_destroy = runs_so_far();
    lifecycle.run(&["destroy", "--yes"])?;
    assert_eq!(runs_so_far(), before_destroy, "destroy resolved the secret");
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(!lifecycle.transcript()?.contains(ARGUMENT_SECRET));
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    assert!(!journal.contains(ARGUMENT_SECRET));
    Ok(())
}

/// A `#Secret` at a generated string argument reaches the provider through
/// the CLI: resolved by its own resolver, masked in the plan, recorded as
/// sensitive, never printed, and not resolved by `destroy`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_arguments_compose_write_only_through_cli() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    const ARGUMENT_SECRET: &str = "write-only-cli-secret-7b931-never-printed";
    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/independent/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    // The resolver counts its runs, so the test can tell which commands used it.
    let secret_command = directory.path().join("argument-secret.sh");
    let runs = directory.path().join("argument-secret.runs");
    write_executable(
        &secret_command,
        &format!(
            "#!/bin/sh\necho run >> {}\nprintf '%s' '{ARGUMENT_SECRET}'\n",
            serde_json::to_string(&runs)?
        ),
    )?;
    let runs_so_far = || fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
    let project = format!("argument-secret-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/independent/fake:fake_provider"
 "example.com/independent/fake/resources/fake_write_only"
)
schema.#Project
name: {project}
let rootToken = schema.#ExecSecret & {{command: {command}}}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/independent/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 resources: only: fake_write_only.#Resource & {{configuration: {{
  value_wo: schema.#WriteOnly & rootToken
  value_wo_version: 1
 }}}}
}}
"#,
        project = serde_json::to_string(&project)?,
        command = serde_json::to_string(&secret_command)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let preview = lifecycle.execute_text(&["plan"])?;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_text.contains("value_wo = (write-only)"),
        "{preview_text}"
    );
    // Composition preserves one resolver call per command.
    assert_eq!(runs_so_far(), 1);

    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 1);
    for row in store.list(&tenant).await? {
        assert!(row.state["value"].is_null());
        assert!(row.state["value_wo"].is_null());
        assert!(!serde_json::to_string(&row)?.contains(ARGUMENT_SECRET));
    }
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 1);
    let pull = lifecycle.run(&["state", "pull"])?;
    assert!(!serde_json::to_string(&pull)?.contains(ARGUMENT_SECRET));
    let before_state = runs_so_far();
    lifecycle.run(&["state", "list"])?;
    assert_eq!(runs_so_far(), before_state);

    // Literals and marked ordinary attributes fail before any secret resolution.
    let before_invalid = runs_so_far();
    let validations = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?
        .matches("write_only: Validate")
        .count();
    for invalid in [
        lifecycle.configuration.replace(
            "schema.#WriteOnly & rootToken",
            "schema.#WriteOnly & \"literal\"",
        ),
        lifecycle.configuration.replace(
            "value_wo: schema.#WriteOnly & rootToken",
            "value: schema.#WriteOnly & rootToken",
        ),
    ] {
        fs::write(lifecycle.directory.path().join("env.cue"), invalid)?;
        let rejected = lifecycle.execute_text(&["plan"])?;
        assert!(!rejected.status.success());
        assert_eq!(runs_so_far(), before_invalid);
        assert_eq!(
            fs::read_to_string(lifecycle.directory.path().join("journal.log"))?
                .matches("write_only: Validate")
                .count(),
            validations
        );
    }
    fs::write(
        lifecycle.directory.path().join("env.cue"),
        &lifecycle.configuration,
    )?;
    let before_destroy = runs_so_far();
    lifecycle.run(&["destroy", "--yes"])?;
    assert_eq!(runs_so_far(), before_destroy, "destroy resolved the secret");
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert!(!lifecycle.transcript()?.contains(ARGUMENT_SECRET));
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    assert!(!journal.contains(ARGUMENT_SECRET));
    Ok(())
}

/// A write-only argument takes a function of another resource's output through
/// the CLI: ordered after the producer, evaluated at apply, handed to the
/// provider, and kept out of the plan, the transcript and state.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_write_only_argument_takes_an_output_expression_through_cli() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;
    use sha2::{Digest as _, Sha256};

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/independent/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    let project = format!("write-only-output-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/independent/fake:fake_provider"
 "example.com/independent/fake/resources/fake_token_source"
 "example.com/independent/fake/resources/fake_write_only"
)
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/independent/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 resources: {{
  producer: fake_token_source.#Resource & {{configuration: name: "first"}}
  only: fake_write_only.#Resource & {{configuration: {{
   value_wo: schema.#Sha256 & {{of: infrastructure.resources.producer.outputs.token}}
   value_wo_version: 1
  }}}}
 }}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let preview = lifecycle.execute_text(&["plan"])?;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_text.contains("value_wo = (write-only)"),
        "{preview_text}"
    );
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 2);
    let rows = store.list(&tenant).await?;
    let token = rows
        .iter()
        .find(|row| row.address.name == "producer")
        .and_then(|row| row.state["token"].as_str())
        .ok_or("producer token missing")?
        .to_owned();
    let consumer = rows
        .iter()
        .find(|row| row.address.name == "only")
        .ok_or("consumer missing")?;
    assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
    assert!(consumer.state["value_wo"].is_null());
    let derived = hex::encode(Sha256::digest(token.as_bytes()));
    let serialized = serde_json::to_string(consumer)?;
    assert!(!serialized.contains(&token) && !serialized.contains(&derived));
    let transcript = lifecycle.transcript()?;
    assert!(!transcript.contains(&token) && !transcript.contains(&derived));
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    assert!(!journal.contains(&token) && !journal.contains(&derived));
    // The provider received the SHA-256 of the producer's token, hashed again
    // here only so the journal never holds the value itself.
    let received = hex::encode(Sha256::digest(derived.as_bytes()));
    assert!(
        journal.contains(&format!("write_only: Create sha256={received}")),
        "{journal}"
    );
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 2);
    lifecycle.run(&["destroy", "--yes"])?;
    Ok(())
}

/// An ephemeral resource, declared with the generated `#Ephemeral` type, is
/// validated while planning, opened only by apply, hashed by a CUE function on
/// the way to a write-only argument, and closed when the run ends.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_ephemeral_resource_feeds_a_write_only_argument_through_cli() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;
    use sha2::{Digest as _, Sha256};

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/independent/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    let project = format!("ephemeral-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/independent/fake:fake_provider"
 "example.com/independent/fake/ephemeral/fake_ephemeral_key"
 "example.com/independent/fake/resources/fake_write_only"
)
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/independent/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 ephemeral: key: fake_ephemeral_key.#Ephemeral & {{configuration: name: "cli"}}
 resources: only: fake_write_only.#Resource & {{configuration: {{
  value_wo: schema.#Sha256 & {{of: infrastructure.ephemeral.key.outputs.value}}
  value_wo_version: 1
 }}}}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let preview = lifecycle.execute_text(&["plan"])?;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    assert!(journal.contains("ephemeral: Validate"), "{journal}");
    assert!(!journal.contains("ephemeral: Open"), "{journal}");
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 1);
    let directory_name = lifecycle
        .directory
        .path()
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or("directory has no name")?;
    let secret = format!("ephemeral-secret-{directory_name}-cli");
    let derived = hex::encode(Sha256::digest(secret.as_bytes()));
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 1);
    let serialized = serde_json::to_string(&rows)?;
    assert!(!serialized.contains(&secret) && !serialized.contains(&derived));
    let transcript = lifecycle.transcript()?;
    assert!(!transcript.contains(&secret) && !transcript.contains(&derived));
    let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
    assert!(!journal.contains(&secret) && !journal.contains(&derived));
    let received = hex::encode(Sha256::digest(derived.as_bytes()));
    assert!(
        journal.contains(&format!("write_only: Create sha256={received}")),
        "{journal}"
    );
    assert_eq!(journal.matches("ephemeral: Open").count(), 1, "{journal}");
    assert!(journal.contains("ephemeral: Close"), "{journal}");
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 1);
    lifecycle.run(&["destroy", "--yes"])?;
    Ok(())
}

/// Generated data source packages type actual CUE inputs, and native selectors
/// resolve fresh lookup results through the CLI.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_data_sources_resolve_native_selectors() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/test/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    let wrapper = directory.path().join("provider-wrapper.sh");
    let launches = directory.path().join("provider-launches.log");
    let shell_quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    write_executable(
        &wrapper,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' started >> {}\nexec {} \"$@\"\n",
            shell_quote(&launches),
            shell_quote(&provider),
        ),
    )?;
    let project = format!("data-source-lifecycle-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/test/fake:fake_provider"
 "example.com/test/fake/data/fake_lookup"
 "example.com/test/fake/resources/fake_plain"
)
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/test/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 data: lookup: fake_lookup.#DataSource & {{configuration: {{name: "outside"}}}}
 resources: {{
  native: fake_plain.#Resource & {{configuration: {{name: infrastructure.data.lookup.outputs.value}}}}
  second_native: fake_plain.#Resource & {{configuration: {{name: infrastructure.data.lookup.outputs.value}}}}
  secret: fake_plain.#Resource & {{configuration: {{name: infrastructure.data.lookup.outputs.secret_value}}}}
 }}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&wrapper)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration.clone(), &backend)?;
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["create"], 3);
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 3);
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 3, "data sources must not create state rows");
    for name in ["native", "second_native"] {
        let consumer = rows
            .iter()
            .find(|row| row.address.name == name)
            .ok_or("consumer missing")?;
        assert_eq!(consumer.state["name"], "lookup:outside");
    }
    let secret = rows
        .iter()
        .find(|row| row.address.name == "secret")
        .ok_or("secret consumer missing")?
        .state["name"]
        .as_str()
        .ok_or("missing secret value")?;
    assert!(secret.starts_with("lookup-secret-"));
    assert!(!lifecycle.transcript()?.contains(secret));

    // A separate apply invocation must read the remote source again, even
    // though no configuration changed and no data state was saved.
    fs::write(
        lifecycle.directory.path().join("lookup-value"),
        "new-remote-value",
    )?;
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["update"], 2);
    let updated = store.list(&tenant).await?;
    assert_eq!(updated.len(), 3);
    for name in ["native", "second_native"] {
        let consumer = updated
            .iter()
            .find(|row| row.address.name == name)
            .ok_or("updated consumer missing")?;
        assert_eq!(consumer.state["name"], "new-remote-value");
    }
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 3);

    let env_cue = lifecycle.directory.path().join("env.cue");
    let journal = lifecycle.directory.path().join("journal.log");
    let before = fs::read_to_string(&journal)?;
    let selector = "name: infrastructure.data.lookup.outputs.value";
    let typed_consumer = "native: fake_plain.#Resource & {configuration: {name: infrastructure.data.lookup.outputs.value}}";
    assert!(configuration.contains(typed_consumer));
    for descriptor in [
        r#"{fromResource: "fake_plain.second_native", attribute: "name"}"#,
        r#"{fromDataSource: "fake_lookup.lookup", attribute: "value"}"#,
    ] {
        let launches_before = fs::read_to_string(&launches)?;
        // Generated types reject the old object at the string field before
        // starting the provider: it is neither a string, a secret nor an
        // output reference, so plain CUE evaluation fails.
        fs::write(
            &env_cue,
            configuration.replacen(selector, &format!("name: {descriptor}"), 1),
        )?;
        let output = lifecycle.execute(&["plan"], &[])?;
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.code(), Some(3), "{printed}");
        assert!(printed.contains("could not be evaluated"), "{printed}");
        assert_eq!(fs::read_to_string(&launches)?, launches_before);
        assert_eq!(fs::read_to_string(&journal)?, before);
        assert_eq!(store.list(&tenant).await?, updated);

        // Untyped fields are checked against the provider schema after the
        // provider starts. No resource or data-source operation may run.
        let untyped_consumer =
            format!("native: {{type: \"fake_plain\", configuration: {{name: {descriptor}}}}}");
        fs::write(
            &env_cue,
            configuration.replacen(typed_consumer, &untyped_consumer, 1),
        )?;
        let output = lifecycle.execute(&["plan"], &[])?;
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{printed}");
        assert!(
            printed.contains("name") && printed.contains("expected string"),
            "{printed}"
        );
        assert_eq!(fs::read_to_string(&journal)?, before);
        assert_eq!(store.list(&tenant).await?, updated);
    }
    fs::write(
        &env_cue,
        configuration.replace("name: \"outside\"", "naem: \"outside\""),
    )?;
    let output = lifecycle.execute(&["plan"], &[])?;
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(3), "{printed}");
    assert!(
        printed.contains("CUE infrastructure configuration could not be evaluated"),
        "{printed}"
    );
    assert!(!printed.contains("naem"), "{printed}");
    assert_eq!(
        fs::read_to_string(&journal)?,
        before,
        "invalid generated configuration reached the provider"
    );
    fs::write(&env_cue, &configuration)?;

    // A read can return sensitive state together with diagnostics. The value
    // must be registered before the diagnostic reaches the JSON CLI envelope.
    fs::write(lifecycle.directory.path().join("lookup-error"), "")?;
    let output = lifecycle.execute(&["plan"], &[])?;
    assert!(!output.status.success());
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(printed.contains("lookup failed"), "{printed}");
    assert!(!printed.contains(secret), "{printed}");
    assert!(!lifecycle.transcript()?.contains(secret));
    assert_eq!(store.list(&tenant).await?, updated);
    fs::remove_file(lifecycle.directory.path().join("lookup-error"))?;
    lifecycle.run(&["destroy", "--yes"])?;
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn data_source_only_cli_invocations_read_without_managed_state() -> TestResult {
    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let project = format!("data-only-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    // This read-only/data-only path does not create the state schema. Set it
    // up explicitly instead of depending on another concurrent test to do so.
    store.migrate().await?;
    let configuration = format!(
        r#"package examples
import "github.com/cuenv/cuenv/schema"
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{source: "example.com/test/fake", path: {provider}, configuration: {{directory: {directory}}}}}
 data: lookup: {{type: "fake_lookup", configuration: {{name: "outside"}}}}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    let mut previous_reads = 0;
    for arguments in [&["plan"][..], &["plan"][..], &["apply", "--yes"][..]] {
        let result = lifecycle.run(arguments)?;
        assert_eq!(
            result["dataSources"],
            serde_json::json!([{
                "address": "data.fake_lookup.lookup", "readAt": "plan",
            }])
        );
        assert_eq!(result["changes"], serde_json::json!([]));
        let journal = fs::read_to_string(lifecycle.directory.path().join("journal.log"))?;
        let reads = journal.matches("lookup: Read name=outside").count();
        assert!(
            reads > previous_reads,
            "each invocation must read again: {journal}"
        );
        previous_reads = reads;
        assert_eq!(
            store.list(&tenant).await?,
            [] as [cuenv_infrastructure::ManagedResource; 0]
        );
        assert_eq!(
            lifecycle.run(&["state", "list"])?["resources"],
            serde_json::json!([])
        );
    }
    // A sensitive map's keys are values too. Echo one in a fresh-process
    // diagnostic; registering the unrelated secret scalar cannot hide it.
    let secret_key = format!(
        "lookup-map-key-{}",
        lifecycle
            .directory
            .path()
            .file_name()
            .ok_or("no directory name")?
            .to_string_lossy()
    );
    fs::write(lifecycle.directory.path().join("lookup-map-error"), "")?;
    let failed = lifecycle.execute(&["plan"], &[])?;
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(!failed.status.success(), "{diagnostic}");
    assert!(
        diagnostic.contains("sensitive map key rejected"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains(&secret_key), "{diagnostic}");
    assert!(!lifecycle.transcript()?.contains(&secret_key));
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

/// Each command is a fresh process with an empty redaction registry. Once the
/// declarations are removed, destroy must recover the lookup-derived sensitivity
/// from managed state rather than reading the lookup or rediscovering references.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn data_source_sensitive_output_stays_redacted_in_fresh_process_destroy() -> TestResult {
    sensitive_data_source_destroy(SensitiveSource::Create).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn malformed_update_retains_data_source_sensitivity_for_fresh_process_destroy() -> TestResult
{
    sensitive_data_source_destroy(SensitiveSource::MalformedUpdate).await
}

enum SensitiveSource {
    Create,
    MalformedUpdate,
}

async fn sensitive_data_source_destroy(source: SensitiveSource) -> TestResult {
    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let secret = format!(
        "lookup-secret-{}",
        directory
            .path()
            .file_name()
            .ok_or("no directory name")?
            .to_string_lossy()
    );
    let project = format!("data-source-destroy-secret-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let declarations = r#"
 data: lookup: {type: "fake_lookup", configuration: {name: "private"}, outputs: secret_value: type: "string"}
 resources: consumer: {
  type: "fake_plain"
  configuration: name: infrastructure.data.lookup.outputs.secret_value
 }
"#;
    let configuration = format!(
        r#"package examples
import "github.com/cuenv/cuenv/schema"
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{source: "example.com/test/fake", path: {provider}, configuration: {{directory: {directory}}}}}
 {declarations}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let initial_configuration = match source {
        SensitiveSource::Create => configuration.clone(),
        SensitiveSource::MalformedUpdate => configuration.replace(
            "infrastructure.data.lookup.outputs.secret_value",
            r#""public-before-update""#,
        ),
    };
    let lifecycle = Lifecycle::from_configuration(directory, initial_configuration, &backend)?;
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 1);
    if matches!(source, SensitiveSource::MalformedUpdate) {
        assert_eq!(
            store.list(&tenant).await?[0].sensitive_attributes,
            [] as [String; 0]
        );
        fs::write(lifecycle.directory.path().join("env.cue"), &configuration)?;
        fs::write(
            lifecycle.directory.path().join("malformed-update-result"),
            "",
        )?;
        let update = lifecycle.execute(&["apply", "--yes"], &[])?;
        assert!(!update.status.success(), "malformed update must fail");
        assert!(
            fs::read_to_string(lifecycle.directory.path().join("journal.log"))?
                .contains("plain: Update committed remotely but returned malformed state")
        );
        fs::remove_file(lifecycle.directory.path().join("malformed-update-result"))?;
        // The provider changed the object but its result was refused: the
        // outcome is unrecorded, so an in-flight marker fences every runner
        // until an operator who checked the object clears it.
        let marker = "cuenv_inflight.fake_plain-consumer";
        assert!(
            store
                .list(&tenant)
                .await?
                .iter()
                .any(|row| row.address.to_string() == marker)
        );
        let refused = lifecycle.execute(&["plan"], &[])?;
        assert!(!refused.status.success(), "a plan must refuse the marker");
        let refusal = format!(
            "{}{}",
            String::from_utf8_lossy(&refused.stdout),
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(refusal.contains(marker), "{refusal}");
        let cleared = lifecycle.execute(&["state", "remove", marker], &[])?;
        assert!(
            cleared.status.success(),
            "{}",
            String::from_utf8_lossy(&cleared.stderr)
        );
    }
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address.to_string(), "fake_plain.consumer");
    match source {
        SensitiveSource::Create => assert_eq!(rows[0].state["name"], secret),
        SensitiveSource::MalformedUpdate => {
            assert_eq!(rows[0].state["name"], "public-before-update");
        }
    }
    assert!(!lifecycle.transcript()?.contains(&secret));

    // fake_plain.name is not sensitive in the provider schema. With both the
    // lookup and consumer absent, only persisted sensitivity can mask this old
    // value in a removal plan or a destroy run in a different process.
    fs::write(
        lifecycle.directory.path().join("env.cue"),
        configuration.replace(declarations, "resources: {}"),
    )?;
    let journal = lifecycle.directory.path().join("journal.log");
    let previous_reads = fs::read_to_string(&journal)?
        .matches("lookup: Read")
        .count();
    assert!(previous_reads > 0);
    let deletion_plan = lifecycle.run(&["plan"])?;
    assert_eq!(deletion_plan["summary"]["delete"], 1);
    assert!(!deletion_plan.to_string().contains(&secret));
    assert!(
        !lifecycle.transcript()?.contains(&secret),
        "fresh-process removal plan leaked the lookup secret"
    );
    assert_eq!(store.list(&tenant).await?, rows);

    let removal = lifecycle.execute_text(&["plan"])?;
    let removal_text = format!(
        "{}{}",
        String::from_utf8_lossy(&removal.stdout),
        String::from_utf8_lossy(&removal.stderr)
    );
    assert!(removal.status.success(), "{removal_text}");
    assert!(removal_text.contains("(sensitive)"), "{removal_text}");
    assert!(!removal_text.contains(&secret), "{removal_text}");

    // Force a diagnostic containing the copied value. This new process must
    // register stored sensitivity before refreshing an undeclared resource.
    let diagnostic_flag = lifecycle.directory.path().join("echo-read-name");
    fs::write(&diagnostic_flag, "")?;
    let refused = lifecycle.execute_text(&["destroy", "--yes"])?;
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(!refused.status.success(), "{diagnostic}");
    assert!(diagnostic.contains("stored name rejected"), "{diagnostic}");
    assert!(!diagnostic.contains(&secret), "{diagnostic}");
    assert_eq!(store.list(&tenant).await?, rows);
    fs::remove_file(diagnostic_flag)?;

    let destroyed = lifecycle.execute_text(&["destroy", "--yes"])?;
    let destroy_text = format!(
        "{}{}",
        String::from_utf8_lossy(&destroyed.stdout),
        String::from_utf8_lossy(&destroyed.stderr)
    );
    assert!(destroyed.status.success(), "{destroy_text}");
    assert!(destroy_text.contains("(sensitive)"), "{destroy_text}");
    assert!(!destroy_text.contains(&secret), "{destroy_text}");
    assert!(
        !lifecycle.transcript()?.contains(&secret),
        "fresh-process destroy leaked the lookup secret"
    );
    assert_eq!(
        fs::read_to_string(&journal)?
            .matches("lookup: Read")
            .count(),
        previous_reads
    );
    assert_eq!(
        store.list(&tenant).await?,
        [] as [cuenv_infrastructure::ManagedResource; 0]
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Native output references through the real CLI, CUE bridge and fake provider.
// ---------------------------------------------------------------------------

const OUTPUT_STACK: &str = r#"package stack
import "github.com/cuenv/cuenv/schema"
Marker: 1
// A definition closes what it declares: typing the producer with the schema
// lets the schema fill in its output references.
#Good: {
	resources: {
		producer: schema.#ManagedResource & {type: "fake_plain", outputs: id: type: "string", configuration: name: "producer"}
		consumer: {type: "fake_plain", configuration: name: _i}
	}
	_i: resources.producer.outputs.id
	...
}
"#;
const OUTPUT_PRODUCER: &str = r#"producer: {type: "fake_plain", outputs: id: type: "string", configuration: name: "producer"}"#;
const PRODUCER_ID: &str = "infrastructure.resources.producer.outputs.id";

struct OutputLifecycle {
    lifecycle: Lifecycle,
    store: TursoStateStore,
    tenant: TenantKey,
    _database: Database,
}

impl OutputLifecycle {
    /// A project whose body uses `@INFRASTRUCTURE@` for state and the fake provider.
    fn new(label: &str, body: &str) -> TestResult<Self> {
        let provider = PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?)
            .canonicalize()?;
        let database = Database::start()?;
        let backend = TursoConfiguration {
            url: database.url().to_owned(),
            authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
        };
        let directory = prepare_directory()?;
        fs::create_dir_all(directory.path().join("stack"))?;
        fs::write(directory.path().join("stack/stack.cue"), OUTPUT_STACK)?;
        let project = format!("{label}-{}", uuid::Uuid::new_v4());
        let infrastructure = format!(
            "state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: \"TURSO_AUTH_TOKEN\"}}}}\n providers: fake: {{source: \"example.com/test/fake\", path: {provider}, configuration: directory: {directory}}}",
            url = serde_json::to_string(&backend.url)?,
            provider = serde_json::to_string(&provider)?,
            directory = serde_json::to_string(directory.path())?,
        );
        let configuration = format!(
            "package examples\nimport (\n \"github.com/cuenv/cuenv/schema\"\n \"github.com/cuenv/cuenv/stack\"\n)\nschema.#Project\nname: {project}\n_marker: stack.Marker\n{body}\n",
            project = serde_json::to_string(&project)?,
            body = body.replace("@INFRASTRUCTURE@", &infrastructure),
        );
        let tenant = TenantKey::try_new(MODULE, &project)?;
        let store = TursoStateStore::try_new(backend.clone())?;
        let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
        Ok(Self {
            lifecycle,
            store,
            tenant,
            _database: database,
        })
    }

    fn journal(&self) -> String {
        fs::read_to_string(self.lifecycle.directory.path().join("journal.log")).unwrap_or_default()
    }

    /// Names passed to fake_plain creates, in the order the provider saw them.
    fn creates(&self) -> Vec<String> {
        self.journal()
            .lines()
            .filter_map(|line| {
                line.split_once("Create name=")
                    .map(|(_, name)| name.to_owned())
            })
            .collect()
    }

    /// Anything the provider did to an object, across every fake resource type.
    fn mutations(&self) -> usize {
        self.journal()
            .lines()
            .filter(|line| {
                line.contains(": Create") || line.contains(": Update") || line.contains(": Delete")
            })
            .count()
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

    /// Run a command that must fail, for the reason named by `expected`.
    fn fails(&self, arguments: &[&str], expected: &str) -> TestResult<String> {
        let output = self.lifecycle.execute(arguments, &[])?;
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "unexpectedly succeeded: {printed}"
        );
        let flattened = printed.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flattened.contains(expected), "wanted {expected}: {printed}");
        Ok(printed)
    }
}

fn outputs_stack(resources: &str) -> String {
    format!("infrastructure: {{\n @INFRASTRUCTURE@\n resources: {{{resources}}}\n}}")
}

/// #566: comprehensions unrelated to any output keep working, and a reference next
/// to them is unknown at plan, ordered, filled with the real value and recorded.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn output_references_coexist_with_unrelated_comprehensions() -> TestResult {
    let unrelated = r#"
_b: "x"
_z: {if _b == "x" {v: 1}}
_o?: string
_y: {if _o == _|_ {v: 1}}
_xs: ["a"]
_w: {for x in _xs {(x): 1}}
config: ci: cuenv: {source: "release", version: [if _o != _|_ {_o}, "0.63.1"][0]}
"#;
    let stack = OutputLifecycle::new(
        "unrelated-comprehensions",
        &format!(
            "{unrelated}{}",
            outputs_stack(&format!(
                "{OUTPUT_PRODUCER}, consumer: {{type: \"fake_plain\", configuration: name: {PRODUCER_ID}}}"
            ))
        ),
    )?;
    let planned = stack.lifecycle.execute_text(&["plan"])?;
    assert!(planned.status.success(), "{planned:?}");
    assert!(String::from_utf8_lossy(&planned.stdout).contains("known after apply"));
    assert_eq!(stack.mutations(), 0, "plan must not change anything");

    stack.lifecycle.run(&["apply", "--yes"])?;
    let creates = stack.creates();
    assert_eq!(creates.len(), 2, "{creates:?}");
    assert_eq!(creates[0], "producer");
    let consumer = stack.record("consumer").await?;
    let producer = stack.record("producer").await?;
    assert_eq!(consumer.dependencies, ["fake_plain.producer"]);
    assert_eq!(consumer.state["name"], producer.state["id"]);
    assert_eq!(producer.dependencies, [] as [String; 0]);

    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.mutations(), 2, "a converged stack must be a no-op");
    Ok(())
}

/// A hidden alias inside an imported definition keeps its edge and its constraint.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn imported_definitions_order_and_record_output_edges() -> TestResult {
    let stack = OutputLifecycle::new(
        "imported-alias",
        "infrastructure: stack.#Good & {\n @INFRASTRUCTURE@\n}",
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.creates()[0], "producer");
    let consumer = stack.record("consumer").await?;
    assert_eq!(consumer.dependencies, ["fake_plain.producer"]);
    assert_eq!(
        consumer.state["name"],
        stack.record("producer").await?.state["id"]
    );
    Ok(())
}

/// An output has no value in CUE, so narrowing, comparing or interpolating one is a
/// CUE error: the plan stops before any provider is asked to change anything.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn an_output_used_as_a_value_fails_before_any_provider_change() -> TestResult {
    let consumer = |name: &str| {
        outputs_stack(&format!(
            "{OUTPUT_PRODUCER}, consumer: {{type: \"fake_plain\", configuration: name: {name}}}"
        ))
    };
    let cases = [
        (
            "narrowed",
            consumer(&format!("{PRODUCER_ID} & \"not-the-output\"")),
        ),
        (
            "interpolated",
            consumer(&format!("\"app-\\({PRODUCER_ID})\"")),
        ),
        (
            "unread-check",
            format!(
                "_check: {PRODUCER_ID} & \"not-the-output\"\ncheck: _check\n{}",
                consumer(PRODUCER_ID)
            ),
        ),
    ];
    for (label, body) in &cases {
        let stack = OutputLifecycle::new(label, body)?;
        stack.fails(&["plan"], "could not be evaluated")?;
        stack.fails(&["apply", "--yes"], "could not be evaluated")?;
        assert_eq!(stack.mutations(), 0, "{label} changed: {}", stack.journal());
        assert!(stack.store.list(&stack.tenant).await?.is_empty(), "{label}");
    }
    Ok(())
}

/// Every way of writing a reference that CUE evaluates to the output itself carries it,
/// wherever it sits and however it got there. Each is applied through a real provider.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn every_way_of_reaching_an_output_is_ordered_and_filled() -> TestResult {
    let cases = [
        ("direct", String::new(), PRODUCER_ID.to_string()),
        (
            "narrowed-to-its-type",
            String::new(),
            format!("{PRODUCER_ID} & {{type: \"string\"}}"),
        ),
        (
            "field-alias",
            format!("_alias: {PRODUCER_ID}\n"),
            "_alias".to_string(),
        ),
        ("let", format!("let L = {PRODUCER_ID}\n"), "L".to_string()),
        (
            "let-of-a-struct",
            "let P = infrastructure.resources.producer\n".to_string(),
            "P.outputs.id".to_string(),
        ),
        (
            "function",
            "#F: {in: _, v: in}\n".to_string(),
            format!("(#F & {{in: {PRODUCER_ID}}}).v"),
        ),
        (
            "inline-struct",
            String::new(),
            format!("({{in: {PRODUCER_ID}, v: in}}).v"),
        ),
        (
            "value-alias",
            format!("_s: {{let W = self, z: {PRODUCER_ID}, y: W.z}}\n"),
            "_s.y".to_string(),
        ),
        (
            "selected-from-a-list",
            String::new(),
            format!("[{PRODUCER_ID}][0]"),
        ),
    ];
    for (label, prefix, name) in &cases {
        let stack = OutputLifecycle::new(
            label,
            &format!(
                "{prefix}{}",
                outputs_stack(&format!(
                    "{OUTPUT_PRODUCER}, consumer: {{type: \"fake_plain\", configuration: name: {name}}}"
                ))
            ),
        )?;
        let planned = stack.lifecycle.execute_text(&["plan"])?;
        assert!(planned.status.success(), "{label}: {planned:?}");
        assert!(
            String::from_utf8_lossy(&planned.stdout).contains("known after apply"),
            "{label}"
        );
        stack.lifecycle.run(&["apply", "--yes"])?;
        assert_eq!(stack.creates()[0], "producer", "{label}");
        let consumer = stack.record("consumer").await?;
        assert_eq!(consumer.dependencies, ["fake_plain.producer"], "{label}");
        assert_eq!(
            consumer.state["name"],
            stack.record("producer").await?.state["id"],
            "{label}"
        );
    }
    Ok(())
}

/// Conditions and loops over what is known work around references: only what decides
/// the structure has to be known at plan.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn references_inside_known_conditions_and_loops_are_filled() -> TestResult {
    let conditional = OutputLifecycle::new(
        "conditional-body",
        &format!(
            "_enabled: true\n{}",
            outputs_stack(&format!(
                "{OUTPUT_PRODUCER}, consumer: {{type: \"fake_plain\", configuration: {{if _enabled {{name: {PRODUCER_ID}}}}}}}"
            ))
        ),
    )?;
    conditional.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(
        conditional.record("consumer").await?.state["name"],
        conditional.record("producer").await?.state["id"]
    );

    // One consumer per producer, named from a key and filled from the loop variable.
    let looped = OutputLifecycle::new(
        "loop-over-producers",
        &format!(
            "_producers: {{a: \"first\", b: \"second\"}}\n{}\ninfrastructure: resources: {{for key, _ in _producers {{\"consumer_\\(key)\": {{type: \"fake_plain\", configuration: name: infrastructure.resources[\"producer_\\(key)\"].outputs.id}}}}}}",
            outputs_stack(
                "for key, name in _producers {\"producer_\\(key)\": {type: \"fake_plain\", outputs: id: type: \"string\", configuration: \"name\": name}}"
            )
        ),
    )?;
    looped.lifecycle.run(&["apply", "--yes"])?;
    for key in ["a", "b"] {
        let consumer = looped.record(&format!("consumer_{key}")).await?;
        assert_eq!(
            consumer.dependencies,
            [format!("fake_plain.producer_{key}")]
        );
        assert_eq!(
            consumer.state["name"],
            looped.record(&format!("producer_{key}")).await?.state["id"]
        );
    }
    Ok(())
}

/// A value computed from outputs is unknown until all of them are, is recorded as
/// depending on each, and converges.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn computed_values_wait_for_every_output_they_read() -> TestResult {
    let stack = OutputLifecycle::new(
        "computed",
        &format!(
            "_other: infrastructure.resources.other.outputs.id\n{}",
            outputs_stack(&format!(
                "{OUTPUT_PRODUCER}, other: {{type: \"fake_plain\", outputs: id: type: \"string\", configuration: name: \"other\"}}, interpolated: {{type: \"fake_plain\", configuration: name: schema.#Format & {{parts: [\"app-\", {PRODUCER_ID}, \"-\", _other]}}}}, concatenated: {{type: \"fake_plain\", configuration: name: schema.#Join & {{items: [{PRODUCER_ID}, \"suffix\"], separator: \"-\"}}}}"
            ))
        ),
    )?;
    let planned = stack.lifecycle.execute_text(&["plan"])?;
    assert!(planned.status.success(), "{planned:?}");
    assert!(String::from_utf8_lossy(&planned.stdout).contains("known after apply"));
    assert_eq!(stack.mutations(), 0, "plan must not change anything");

    stack.lifecycle.run(&["apply", "--yes"])?;
    let producer = stack.record("producer").await?;
    let other = stack.record("other").await?;
    let producer_id = producer.state["id"].as_str().ok_or("no id")?;
    let other_id = other.state["id"].as_str().ok_or("no id")?;
    let interpolated = stack.record("interpolated").await?;
    assert_eq!(
        interpolated.state["name"],
        format!("app-{producer_id}-{other_id}")
    );
    assert_eq!(
        interpolated.dependencies,
        ["fake_plain.other", "fake_plain.producer"]
    );
    let concatenated = stack.record("concatenated").await?;
    assert_eq!(concatenated.state["name"], format!("{producer_id}-suffix"));
    assert_eq!(concatenated.dependencies, ["fake_plain.producer"]);

    let mutations = stack.mutations();
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(
        stack.mutations(),
        mutations,
        "a converged stack must be a no-op"
    );
    Ok(())
}

/// A declared output is checked against the provider's schema while planning, whether or
/// not anything reads it: otherwise its value could only be refused once it exists.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn an_output_declared_with_the_wrong_type_is_refused_while_planning() -> TestResult {
    let stack = OutputLifecycle::new(
        "unread-output-wrong-type",
        &outputs_stack(
            r#"producer: {type: "fake_plain", outputs: id: type: "number", configuration: name: "producer"}"#,
        ),
    )?;
    stack.fails(
        &["plan"],
        "native CUE output declaration type does not match the provider schema",
    )?;
    stack.fails(
        &["apply", "--yes"],
        "native CUE output declaration type does not match the provider schema",
    )?;
    assert_eq!(stack.mutations(), 0);
    Ok(())
}

/// An output is declared with its type alone: a constraint conflicts with the
/// schema's reference, so CUE refuses the configuration.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_refined_output_declaration_is_refused_as_a_declaration() -> TestResult {
    let stack = OutputLifecycle::new(
        "refined-output",
        &outputs_stack(&format!(
            "producer: {{type: \"fake_plain\", outputs: id: string & =~\"^a\", configuration: name: \"producer\"}}, consumer: {{type: \"fake_plain\", configuration: name: {PRODUCER_ID}}}"
        )),
    )?;
    stack.fails(&["plan"], "could not be evaluated")?;
    assert_eq!(stack.mutations(), 0);
    Ok(())
}

/// A definition with a conditional field reading something outside of it used to
/// crash the evaluator as soon as it was instantiated.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_conditional_field_in_a_definition_reads_what_is_outside_it() -> TestResult {
    let stack = OutputLifecycle::new(
        "conditional-definition",
        &format!(
            "_name: \"from-outside\"\n#Settings: {{if true {{name: _name}}}}\n{}",
            outputs_stack("consumer: {type: \"fake_plain\", configuration: #Settings}")
        ),
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(
        stack.record("consumer").await?.state["name"],
        "from-outside"
    );
    Ok(())
}

/// A sensitive output keeps a value computed from it out of plans and logs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_value_computed_from_a_sensitive_output_stays_masked() -> TestResult {
    let stack = OutputLifecycle::new(
        "sensitive-computed",
        &token_stack(
            "schema.#Format & {parts: [\"bearer \", infrastructure.resources.producer.outputs.token]}",
            "source",
        ),
    )?;
    let planned = stack.lifecycle.execute_text(&["plan"])?;
    assert!(planned.status.success(), "{planned:?}");
    let applied = stack.lifecycle.execute_text(&["apply", "--yes"])?;
    assert!(applied.status.success(), "{applied:?}");
    let producer = stack.record("producer").await?;
    let consumer = stack.record("consumer").await?;
    let token = producer.state["token"].as_str().ok_or("no token")?;
    assert_eq!(consumer.state["config"]["token"], format!("bearer {token}"));
    assert_eq!(consumer.sensitive_attributes, ["config"]);
    stack.lifecycle.execute_text(&["plan"])?;
    let transcript = stack.lifecycle.transcript()?;
    assert!(!transcript.contains(token));
    assert!(!transcript.contains(&format!("bearer {token}")));
    Ok(())
}

/// A reference to an output the provider does not declare as a scalar stops the run
/// by name before anything changes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_reference_to_a_non_scalar_output_stops_the_run() -> TestResult {
    let stack = OutputLifecycle::new(
        "non-scalar-output",
        &outputs_stack(
            "producer: {type: \"fake_dyn\", outputs: data: type: \"string\", configuration: name: \"producer\"}, later: {type: \"fake_plain\", configuration: name: infrastructure.resources.producer.outputs.data}",
        ),
    )?;
    stack.fails(
        &["apply", "--yes"],
        "output fake_dyn.producer.data source must be a scalar provider output",
    )?;
    assert_eq!(stack.mutations(), 0);
    assert!(!stack.creates().contains(&"later".to_string()));
    assert!(stack.record("later").await.is_err());
    Ok(())
}

/// A default over an absent optional field reads nothing, and stays ordinary CUE.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_default_over_an_absent_optional_field_is_ordinary_cue() -> TestResult {
    let stack = OutputLifecycle::new(
        "optional-fallback",
        &format!(
            "_x: {{a?: string}}\n{}",
            outputs_stack(
                "consumer: {type: \"fake_plain\", configuration: name: *_x.a | \"fallback\"}"
            )
        ),
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.record("consumer").await?.state["name"], "fallback");
    Ok(())
}

fn token_stack(token: &str, source: &str) -> String {
    outputs_stack(&format!(
        "producer: {{type: \"fake_token_source\", outputs: token: type: \"string\", configuration: name: \"{source}\"}}, consumer: {{type: \"fake_token_consumer\", configuration: config: {{token: {token}, label: \"ordinary-sibling\"}}}}"
    ))
}

/// A sensitive output reaches a nested destination, is marked sensitive, recorded
/// as a dependency, and never printed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn sensitive_nested_destinations_stay_masked_and_recorded() -> TestResult {
    let stack = OutputLifecycle::new(
        "sensitive-nested",
        &token_stack("infrastructure.resources.producer.outputs.token", "source"),
    )?;
    let planned = stack.lifecycle.execute_text(&["plan"])?;
    assert!(planned.status.success(), "{planned:?}");
    let applied = stack.lifecycle.execute_text(&["apply", "--yes"])?;
    assert!(applied.status.success(), "{applied:?}");
    let producer = stack.record("producer").await?;
    let consumer = stack.record("consumer").await?;
    let token = producer.state["token"].as_str().ok_or("no token")?;
    assert_ne!(token, "");
    assert_eq!(consumer.state["config"]["token"], token);
    assert_eq!(consumer.dependencies, ["fake_token_source.producer"]);
    assert_eq!(consumer.sensitive_attributes, ["config"]);
    stack.lifecycle.execute_text(&["plan"])?;
    assert!(!stack.lifecycle.transcript()?.contains(token));
    Ok(())
}

/// A replacement first revealed by the final plan stops before the consumer changes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn final_plan_replacement_leaves_the_consumer_unchanged() -> TestResult {
    let stack = OutputLifecycle::new(
        "late-replacement",
        &token_stack("\"ordinary-existing-token\"", "first"),
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    let before = stack.record("consumer").await?;
    fs::write(
        stack
            .lifecycle
            .directory
            .path()
            .join("token-consumer-late-replace"),
        b"",
    )?;
    let edited = stack
        .lifecycle
        .configuration
        .replace(
            "\"ordinary-existing-token\"",
            "infrastructure.resources.producer.outputs.token",
        )
        .replace("name: \"first\"", "name: \"second\"");
    fs::write(stack.lifecycle.directory.path().join("env.cue"), edited)?;
    stack.fails(&["apply", "--yes"], "not in the confirmed plan")?;
    let after = stack.record("consumer").await?;
    assert_eq!(before.state, after.state);
    assert_eq!(before.generation, after.generation);
    Ok(())
}

/// Each step of a chain specializes from the same snapshot with exact edges.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn output_chains_specialize_in_order_with_exact_edges() -> TestResult {
    let stack = OutputLifecycle::new(
        "output-chain",
        &outputs_stack(&format!(
            "{OUTPUT_PRODUCER}, middle: {{type: \"fake_plain\", outputs: id: type: \"string\", configuration: name: {PRODUCER_ID}}}, last: {{type: \"fake_plain\", configuration: name: infrastructure.resources.middle.outputs.id}}"
        )),
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.creates()[0], "producer");
    let producer = stack.record("producer").await?;
    let middle = stack.record("middle").await?;
    let last = stack.record("last").await?;
    assert_eq!(middle.dependencies, ["fake_plain.producer"]);
    assert_eq!(last.dependencies, ["fake_plain.middle"]);
    assert_eq!(middle.state["name"], producer.state["id"]);
    assert_eq!(last.state["name"], middle.state["id"]);
    Ok(())
}

/// A separate infrastructure package follows the same contract as an inline one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn separate_infrastructure_packages_share_the_output_contract() -> TestResult {
    let stack = OutputLifecycle::new(
        "separate-package",
        &outputs_stack(&format!(
            "{OUTPUT_PRODUCER}, consumer: {{type: \"fake_plain\", configuration: name: {PRODUCER_ID}}}"
        )),
    )?;
    let directory = stack.lifecycle.directory.path();
    let (project, infrastructure) = stack
        .lifecycle
        .configuration
        .split_once("infrastructure: {")
        .ok_or("missing infrastructure declaration")?;
    fs::write(
        directory.join("env.cue"),
        project
            .replace(" \"github.com/cuenv/cuenv/stack\"\n", "")
            .replace("_marker: stack.Marker\n", ""),
    )?;
    fs::create_dir(directory.join("infra"))?;
    fs::write(
        directory.join("infra/stack.cue"),
        format!(
            "package infrastructure\nimport \"github.com/cuenv/cuenv/schema\"\n_b: \"x\"\n_z: {{if _b == \"x\" {{v: 1}}}}\ninfrastructure: schema.#Infrastructure & {{{infrastructure}"
        ),
    )?;
    fs::write(
        directory.join(".infrastructure.cue"),
        "package examples\ndirectory: \"infra\"\n\"package\": \"infrastructure\"\nprojectPackage: \"examples\"\n",
    )?;
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.creates()[0], "producer");
    assert_eq!(
        stack.record("consumer").await?.dependencies,
        ["fake_plain.producer"]
    );
    fs::write(
        directory.join("infra/control.cue"),
        format!(
            "package infrastructure\n_o: {PRODUCER_ID}\ninfrastructure: resources: consumer: configuration: extra: _o & \"x\"\n"
        ),
    )?;
    let before = stack.mutations();
    stack.fails(&["plan"], "could not be evaluated")?;
    assert_eq!(stack.mutations(), before);
    Ok(())
}

/// #597: a lookup that returns a list of objects feeds one element's field.
fn groups_stack(name: &str) -> String {
    format!(
        "infrastructure: {{\n @INFRASTRUCTURE@\n data: groups: {{type: \"fake_groups\", configuration: name: {name:?}, outputs: result: type: \"list\"}}\n resources: consumer: {{type: \"fake_plain\", configuration: name: schema.#Select & {{from: infrastructure.data.groups.outputs.result, path: [0, \"id\"], type: \"string\"}}}}\n}}"
    )
}

/// #597: `result[0].id` resolves to the selected element's field and the stack converges.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_list_output_element_field_feeds_a_resource() -> TestResult {
    let stack = OutputLifecycle::new("list-output", &groups_stack("Zone Read"))?;
    let planned = stack.lifecycle.execute_text(&["plan"])?;
    assert!(planned.status.success(), "{planned:?}");
    assert!(
        String::from_utf8_lossy(&planned.stdout).contains("group-zone-read"),
        "{planned:?}"
    );
    assert_eq!(stack.mutations(), 0, "plan must not change anything");
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.creates(), ["group-zone-read"]);
    assert_eq!(
        stack.record("consumer").await?.state["name"],
        "group-zone-read"
    );
    stack.lifecycle.run(&["apply", "--yes"])?;
    assert_eq!(stack.mutations(), 1, "a converged stack must be a no-op");
    Ok(())
}

/// #597: a selected element the provider did not return fails the plan by name,
/// rather than leaving the destination unknown.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn a_missing_list_element_fails_the_plan() -> TestResult {
    let stack = OutputLifecycle::new("missing-element", &groups_stack("Missing"))?;
    stack.fails(&["plan"], "result[0].id does not exist")?;
    assert_eq!(stack.mutations(), 0);
    assert!(stack.record("consumer").await.is_err());
    Ok(())
}

/// #597 through generated types: the generated `#Outputs` types the list, the
/// project narrows it to the element it reads, and the selected field applies.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the fake provider and Turso/sqld; see module documentation"]
async fn generated_list_outputs_select_an_element_field() -> TestResult {
    use cuenv_infrastructure::Cancellation;
    use cuenv_infrastructure::cue_types::{self, ProviderRelease};
    use cuenv_infrastructure::registry::ProviderSource;

    let provider =
        PathBuf::from(std::env::var("CUENV_INFRASTRUCTURE_TEST_FAKE_PROVIDER")?).canonicalize()?;
    let database = Database::start()?;
    let backend = TursoConfiguration {
        url: database.url().to_owned(),
        authentication_token: std::env::var("TURSO_AUTH_TOKEN").ok(),
    };
    let directory = prepare_directory()?;
    let (schema, _) = cue_types::load_schema(&provider, &Cancellation::default()).await?;
    let source = ProviderSource::parse("example.com/test/fake")?;
    let types = cue_types::render(
        &schema,
        ProviderRelease {
            source: &source,
            version: "0.0.0",
        },
    )?;
    for (relative, content) in &types.files {
        let path = directory.path().join(&types.directory).join(relative);
        fs::create_dir_all(path.parent().ok_or("generated file has no parent")?)?;
        fs::write(path, content)?;
    }
    let project = format!("generated-list-output-{}", uuid::Uuid::new_v4());
    let tenant = TenantKey::try_new(MODULE, &project)?;
    let store = TursoStateStore::try_new(backend.clone())?;
    let configuration = format!(
        r#"package examples
import (
 "github.com/cuenv/cuenv/schema"
 "example.com/test/fake:fake_provider"
 "example.com/test/fake/data/fake_groups"
 "example.com/test/fake/resources/fake_plain"
)
schema.#Project
name: {project}
infrastructure: {{
 state: turso: {{url: {url}, token: {{cuenvPassthrough: true, name: "TURSO_AUTH_TOKEN"}}}}
 providers: fake: {{
  source: "example.com/test/fake"
  path: {provider}
  schemaDigest: {digest}
  configuration: fake_provider.#Configuration & {{directory: {directory}}}
 }}
 data: {{
  zone: fake_groups.#DataSource & {{configuration: name: "Zone Read"}}
  everything: fake_groups.#DataSource
 }}
 resources: consumer: fake_plain.#Resource & {{configuration: name: schema.#Select & {{from: infrastructure.data.zone.outputs.result, path: [0, "id"], type: "string"}}}}
}}
"#,
        project = serde_json::to_string(&project)?,
        url = serde_json::to_string(&backend.url)?,
        provider = serde_json::to_string(&provider)?,
        digest = serde_json::to_string(&types.schema_digest)?,
        directory = serde_json::to_string(directory.path())?,
    );
    let lifecycle = Lifecycle::from_configuration(directory, configuration, &backend)?;
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["create"], 1);
    assert_eq!(lifecycle.run(&["apply", "--yes"])?["applied"]["create"], 1);
    let rows = store.list(&tenant).await?;
    assert_eq!(rows.len(), 1, "data sources must not create state rows");
    assert_eq!(rows[0].state["name"], "group-zone-read");
    assert_eq!(lifecycle.run(&["plan"])?["summary"]["unchanged"], 1);
    lifecycle.run(&["destroy", "--yes"])?;
    Ok(())
}
