//! Infrastructure sync provider: regenerates the CUE types of every
//! infrastructure provider `cuenv.lock` pins.
//!
//! It reads `cuenv.lock` and the import declarations of the module's CUE
//! files, never an evaluation, so it can restore generated packages the
//! project imports but that are missing. Each pinned release is installed
//! (requiring the pinned archive), its schema must still have the pinned
//! digest, and its types are rendered into `cue.mod/gen`. The archive is
//! pinned, so a different digest means cuenv now digests the schema
//! differently (an upgrade, for example one that adds ephemeral resources to
//! the digest), never that the provider changed; an explicit `cuenv sync`
//! then re-pins the digest and says so. A provider the CUE
//! imports but the lockfile does not pin is pinned at its newest stable
//! release when [`ImportPins::Pin`] is asked for, and reported otherwise.

use async_trait::async_trait;
use cuenv_core::Result;
use cuenv_infrastructure::cue_types::SchemaDigestDrift;
use cuenv_infrastructure::registry::ProviderSource;
use cuenv_manifest::lockfile::{LockedInfrastructureProvider, Lockfile};

use crate::cli::CliError;
use crate::commands::infrastructure::provider;
use crate::commands::infrastructure::types::{self, Generation, Module};
use crate::commands::sync::provider::{SyncMode, SyncProvider, SyncRequest, SyncResult};

/// Sync provider for generated infrastructure provider types.
pub struct InfrastructureSyncProvider;

/// What to do with a provider the project's CUE imports but `cuenv.lock` does
/// not pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportPins {
    /// Pin it at its newest stable release: `cuenv sync` and
    /// `cuenv infrastructure init`, which are asked for explicitly.
    Pin,
    /// Fail naming it. Automatic sync before an ordinary command uses this:
    /// it never reaches the network to choose a version.
    Report,
}

impl InfrastructureSyncProvider {
    /// Regenerate the types of every pinned provider, handling imported but
    /// unpinned providers as `pins` says.
    ///
    /// # Errors
    ///
    /// As [`SyncProvider::sync`].
    pub async fn restore(request: SyncRequest<'_>, pins: ImportPins) -> Result<SyncResult> {
        sync_module(request, pins)
            .await
            .map_err(|error| cli_error(&error))
    }
}

#[async_trait]
impl SyncProvider for InfrastructureSyncProvider {
    fn name(&self) -> &'static str {
        "infrastructure"
    }

    // The lockfile belongs to the CUE module, so path and workspace scope
    // are the same.
    async fn sync(&self, request: SyncRequest<'_>) -> Result<SyncResult> {
        Self::restore(request, ImportPins::Pin).await
    }
}

fn cli_error(error: &CliError) -> cuenv_core::Error {
    match error.help() {
        Some(help) => cuenv_core::Error::configuration(format!("{}\n{help}", error.message())),
        None => cuenv_core::Error::configuration(error.message().to_string()),
    }
}

async fn sync_module(
    request: SyncRequest<'_>,
    pins: ImportPins,
) -> std::result::Result<SyncResult, CliError> {
    let module = Module::containing(request.path)?;
    if pins == ImportPins::Pin {
        // Automatic sync before an ordinary command is on the hot path, and
        // that command warns when it evaluates the module.
        module.warn_on_schema_mismatch();
    }
    let lockfile = module.lockfile()?;
    let mut lines = Vec::new();
    let mut out_of_date = Vec::new();
    let repins: Vec<(String, String)> = Vec::new();
    let pins_current_digest = false;
    let mut unpinned = types::unpinned_imports(&module, &lockfile);
    let patterns = types::gitignore_patterns(&lockfile)?;
    if types::sync_gitignore(&module, &patterns, &request.options.mode)? {
        match request.options.mode {
            SyncMode::Write => lines.push(".gitignore: updated".to_string()),
            SyncMode::DryRun => lines.push("Would update .gitignore".to_string()),
            SyncMode::Check => {
                out_of_date.push(".gitignore".to_string());
            }
        }
    }
    if lockfile.infrastructure_providers.is_empty() {
        lines.push("No infrastructure providers are pinned in cuenv.lock.".to_string());
    }
    let sync = PinSync {
        module: &module,
        mode: &request.options.mode,
        pins,
    };
    let mut outcome = PinOutcome {
        lines,
        out_of_date,
        repins,
        pins_current_digest,
    };
    // One provider failing must not stop the rest: its types are what the
    // module's other imports need, and every later sync step that evaluates
    // the module would fail on whichever types were never written.
    let mut failures: Vec<(String, CliError)> = Vec::new();
    for (source_text, pin) in &lockfile.infrastructure_providers {
        if let Err(error) = sync.pin(source_text, pin, &mut outcome).await {
            failures.push((source_text.clone(), error));
        }
    }
    let PinOutcome {
        mut lines,
        mut out_of_date,
        repins,
        pins_current_digest,
    } = outcome;
    if !repins.is_empty() {
        repin_digests(&module, repins)?;
    } else if let Some(raised) = raised(&lockfile)
        && pins == ImportPins::Pin
        && pins_current_digest
    {
        let summary = format!(
            "cuenv.lock: format version {} -> {}",
            lockfile.version, raised.version
        );
        match request.options.mode {
            SyncMode::Write => {
                raised
                    .save(&module.lockfile_path())
                    .map_err(|error| CliError::config(error.to_string()))?;
                lines.push(format!(
                    "{summary} (its pins follow the current schema digest contract, so older \
                     cuenv releases refuse it instead of re-pinning; review and commit it)"
                ));
            }
            SyncMode::DryRun => lines.push(format!("Would raise {summary}")),
            SyncMode::Check => out_of_date.push(summary),
        }
    }
    if pins == ImportPins::Pin && !unpinned.is_empty() {
        match request.options.mode {
            SyncMode::Write => {
                // A provider that cannot be pinned does not stop the others,
                // and does not hide a lockfile pin that failed before it.
                for provider in &unpinned {
                    match pin_import(&module, provider).await {
                        Ok(line) => lines.push(line),
                        Err(error) => failures.push((provider.source.to_string(), error)),
                    }
                }
                unpinned.clear();
            }
            SyncMode::DryRun => {
                lines.extend(std::mem::take(&mut unpinned).into_iter().map(|provider| {
                    format!(
                        "Would pin {} at its newest stable release (imported by {})",
                        provider.source,
                        provider.imported_by.display()
                    )
                }));
            }
            SyncMode::Check => {}
        }
    }
    if let Some(error) = failures_error(failures) {
        return Err(error);
    }
    if !unpinned.is_empty() {
        return Err(unpinned_error(&unpinned));
    }
    if !out_of_date.is_empty() {
        return Err(CliError::config_with_help(
            format!(
                "Generated infrastructure provider types are out of date:\n{}",
                out_of_date.join("\n")
            ),
            "Run `cuenv sync infrastructure` (or `cuenv sync`) to regenerate them from cuenv.lock.",
        ));
    }
    Ok(SyncResult::success(lines.join("\n")))
}

/// What syncing one pin changes, collected across the pins.
struct PinOutcome {
    lines: Vec<String>,
    out_of_date: Vec<String>,
    repins: Vec<(String, String)>,
    pins_current_digest: bool,
}

/// What syncing a pin needs besides the pin.
struct PinSync<'sync> {
    module: &'sync Module,
    mode: &'sync SyncMode,
    pins: ImportPins,
}

impl PinSync<'_> {
    /// Install one pinned release, check its digest and write its types.
    async fn pin(
        &self,
        source_text: &str,
        pin: &LockedInfrastructureProvider,
        outcome: &mut PinOutcome,
    ) -> std::result::Result<(), CliError> {
        let source = ProviderSource::parse(source_text)
            .map_err(|error| types::infrastructure_error(&error))?;
        let platforms = crate::commands::infrastructure::types::pinned_archives(pin);
        let generated = Generation {
            source: &source,
            version: &pin.version,
            platforms: &platforms,
        }
        .run()
        .await?;
        outcome.lines.extend(
            generated
                .warnings
                .iter()
                .map(|warning| format!("warning: {source}: {warning}")),
        );
        let generated = generated.types;
        outcome.pins_current_digest |= generated.schema_digest == pin.schema_digest;
        if generated.schema_digest != pin.schema_digest {
            if self.pins == ImportPins::Report {
                return Err(digest_drift_error(&SchemaDigestDrift {
                    source: &source.to_string(),
                    version: &pin.version,
                    reported: &generated.schema_digest,
                    pinned: &pin.schema_digest,
                }));
            }
            // The pinned archive produced this schema, so only cuenv's own
            // digest of it changed. Re-pin it, visibly.
            let summary = format!(
                "{source} {}: schema digest {} -> {}",
                pin.version, pin.schema_digest, generated.schema_digest
            );
            match self.mode {
                SyncMode::Write => {
                    outcome.lines.push(format!(
                        "{summary} (re-pinned in cuenv.lock; review and commit it)"
                    ));
                    outcome
                        .repins
                        .push((source_text.to_string(), generated.schema_digest.clone()));
                }
                SyncMode::DryRun => outcome.lines.push(format!("Would re-pin {summary}")),
                SyncMode::Check => outcome.out_of_date.push(format!("cuenv.lock: {summary}")),
            }
        }
        let differences = types::differences(self.module, &generated)?;
        if differences.is_empty() {
            outcome
                .lines
                .push(format!("{source} {}: up to date", pin.version));
            return Ok(());
        }
        let summary = format!(
            "{source} {}: {} file(s) to write, {} to remove",
            pin.version,
            differences.changed.len(),
            differences.removed.len()
        );
        match self.mode {
            SyncMode::Write => {
                types::write(self.module, &generated)?;
                outcome.lines.push(format!(
                    "{source} {}: wrote {}",
                    pin.version,
                    generated.directory.display()
                ));
            }
            SyncMode::DryRun => outcome.lines.push(format!("Would update {summary}")),
            SyncMode::Check => {
                outcome.out_of_date.push(summary);
                for path in differences.changed.iter().chain(&differences.removed) {
                    outcome.out_of_date.push(format!("  {}", path.display()));
                }
            }
        }
        Ok(())
    }
}

/// The error for providers that failed while the rest were generated: the one
/// failure as it is, several as one list, each named, so the root cause is
/// said once instead of buried under what follows from it.
fn failures_error(mut failures: Vec<(String, CliError)>) -> Option<CliError> {
    if failures.len() <= 1 {
        return failures.pop().map(|(_, error)| error);
    }
    let message = failures
        .iter()
        .map(|(source, error)| format!("{source}: {}", error.message()))
        .collect::<Vec<_>>()
        .join("\n");
    let mut helps: Vec<&str> = Vec::new();
    for help in failures.iter().filter_map(|(_, error)| error.help()) {
        if !helps.contains(&help) {
            helps.push(help);
        }
    }
    let message = format!(
        "{} infrastructure providers failed; the others were still generated:\n{message}",
        failures.len()
    );
    Some(if helps.is_empty() {
        CliError::config(message)
    } else {
        CliError::config_with_help(message, helps.join("\n"))
    })
}

/// Imported providers `cuenv.lock` does not pin. Sync cannot choose their
/// versions: a pin is an exact, reviewed release.
fn unpinned_error(unpinned: &[types::UnpinnedProvider]) -> CliError {
    let imports = unpinned
        .iter()
        .map(|provider| {
            format!(
                "  {} (imported by {})",
                provider.source,
                provider.imported_by.display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let commands = unpinned
        .iter()
        .map(|provider| {
            format!(
                "  cuenv infrastructure provider add {}@<version>",
                provider.source
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    CliError::config_with_help(
        format!(
            "CUE files import infrastructure providers that cuenv.lock does not pin:\n{imports}"
        ),
        format!(
            "Pin an exact release of each, then commit cuenv.lock; the CUE module cannot \
             evaluate until its generated types exist:\n{commands}"
        ),
    )
}

/// The error for a drift that automatic sync may not re-pin.
fn digest_drift_error(drift: &SchemaDigestDrift<'_>) -> CliError {
    CliError::config_with_help(drift.message(), drift.help())
}

/// The lockfile at the format version that holds the current digest contract,
/// when it is not there yet.
///
/// A lockfile written by an older cuenv at version 5 reads fine in every
/// release, and an older cuenv re-pins a digest it does not know; only a
/// newer format version keeps it from doing that.
fn raised(lockfile: &Lockfile) -> Option<Lockfile> {
    let required = lockfile.required_version();
    (lockfile.version < required).then(|| {
        let mut raised = lockfile.clone();
        raised.version = required;
        raised
    })
}

/// Record the new schema digests in `cuenv.lock`, leaving versions and archives as pinned.
fn repin_digests(
    module: &Module,
    repins: Vec<(String, String)>,
) -> std::result::Result<(), CliError> {
    let mut lockfile = module.lockfile()?;
    for (source, digest) in repins {
        let mut pin = lockfile
            .infrastructure_providers
            .get(&source)
            .cloned()
            .ok_or_else(|| {
                CliError::config(format!("{source} is no longer pinned in cuenv.lock"))
            })?;
        pin.schema_digest = digest;
        lockfile
            .upsert_infrastructure_provider(source, pin)
            .map_err(|error| CliError::config(error.to_string()))?;
    }
    lockfile
        .save(&module.lockfile_path())
        .map_err(|error| CliError::config(error.to_string()))
}

/// Pin an imported provider at the newest stable release its registry lists,
/// writing its types, and say which version was chosen.
async fn pin_import(
    module: &Module,
    provider: &types::UnpinnedProvider,
) -> std::result::Result<String, CliError> {
    let version = provider::newest_stable_release(&provider.source)
        .await
        .map_err(|error| {
            CliError::config_with_help(
                format!(
                    "cannot choose a version for {}, imported by {}: {}",
                    provider.source,
                    provider.imported_by.display(),
                    error.message()
                ),
                format!(
                    "Pin an exact release yourself: `cuenv infrastructure provider add {}@<version>`.",
                    provider.source
                ),
            )
        })?;
    provider::pin(module, &provider.source, &version).await?;
    Ok(format!(
        "{} {version}: pinned (newest stable release, imported by {}); review it and commit cuenv.lock",
        provider.source,
        provider.imported_by.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::CommandExecutor;
    use crate::commands::sync::provider::{SyncOptions, SyncScope};
    use std::path::Path;

    /// A module whose project imports a provider its lockfile does not pin.
    fn module_importing_unpinned() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
        std::fs::write(
            root.path().join("cue.mod/module.cue"),
            "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("env.cue"),
            "package cuenv\nimport \"registry.terraform.io/hashicorp/random/resources/random_id\"\n",
        )
        .unwrap();
        root
    }

    async fn run(root: &Path, mode: SyncMode, pins: ImportPins) -> Result<SyncResult> {
        let executor = CommandExecutor::new("cuenv".to_string());
        let options = SyncOptions {
            mode,
            ..SyncOptions::default()
        };
        InfrastructureSyncProvider::restore(
            SyncRequest {
                path: root,
                package: "cuenv",
                options: &options,
                scope: SyncScope::Path,
                executor: &executor,
            },
            pins,
        )
        .await
    }

    #[tokio::test]
    async fn a_dry_run_says_what_it_would_pin_and_writes_nothing() {
        let root = module_importing_unpinned();

        let result = run(root.path(), SyncMode::DryRun, ImportPins::Pin)
            .await
            .unwrap();

        assert!(
            result.output.contains(
                "Would pin registry.terraform.io/hashicorp/random at its newest stable release (imported by env.cue)"
            ),
            "{}",
            result.output
        );
        assert!(!root.path().join("cuenv.lock").exists());
        assert!(!root.path().join("cue.mod/gen").exists());
    }

    #[tokio::test]
    async fn a_check_fails_on_an_unpinned_import_without_pinning() {
        let root = module_importing_unpinned();

        let error = run(root.path(), SyncMode::Check, ImportPins::Pin)
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("does not pin"), "{error}");
        assert!(
            error.contains("registry.terraform.io/hashicorp/random"),
            "{error}"
        );
        assert!(!root.path().join("cuenv.lock").exists());
    }

    #[tokio::test]
    async fn automatic_sync_reports_an_unpinned_import_and_never_picks_a_version() {
        let root = module_importing_unpinned();

        let error = run(root.path(), SyncMode::Write, ImportPins::Report)
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("does not pin"), "{error}");
        assert!(!error.contains("newest stable"), "{error}");
        assert!(!root.path().join("cuenv.lock").exists());
    }

    const PINNED_RANDOM: &str = "version = 5\n[infrastructure_providers.\"registry.terraform.io/hashicorp/random\"]\nversion = \"3.9.1\"\nschema_digest = \"sha256:%DIGEST%\"\n[infrastructure_providers.\"registry.terraform.io/hashicorp/random\".platforms]\nlinux_amd64 = \"sha256:%ARCHIVE%\"\n";

    #[test]
    fn a_re_pin_changes_only_the_schema_digest() {
        let root = module_importing_unpinned();
        let old = "a".repeat(64);
        let new = "c".repeat(64);
        let archive = "d".repeat(64);
        let lock = PINNED_RANDOM
            .replace("%DIGEST%", &old)
            .replace("%ARCHIVE%", &archive);
        std::fs::write(root.path().join("cuenv.lock"), lock).unwrap();
        let module = Module::containing(root.path()).unwrap();

        repin_digests(
            &module,
            vec![(
                "registry.terraform.io/hashicorp/random".to_string(),
                format!("sha256:{new}"),
            )],
        )
        .unwrap();

        let pins = module.lockfile().unwrap().infrastructure_providers;
        let pin = &pins["registry.terraform.io/hashicorp/random"];
        assert_eq!(pin.schema_digest, format!("sha256:{new}"));
        assert_eq!(pin.version, "3.9.1");
        assert_eq!(pin.platforms["linux_amd64"], format!("sha256:{archive}"));
    }

    #[tokio::test]
    async fn sync_infrastructure_warns_when_the_cli_is_older_than_the_schema() {
        let root = crate::commands::schema_compat::module_with_schema(
            &crate::commands::schema_compat::schema_version_above_cli(),
        );
        let module_root = root.path().to_path_buf();
        assert!(!crate::commands::schema_compat::has_warned_about(
            &module_root
        ));

        run(root.path(), SyncMode::Write, ImportPins::Pin)
            .await
            .unwrap();

        assert!(crate::commands::schema_compat::has_warned_about(
            &module_root
        ));
    }

    #[tokio::test]
    async fn automatic_sync_leaves_the_warning_to_the_command_that_evaluates() {
        let root = crate::commands::schema_compat::module_with_schema(
            &crate::commands::schema_compat::schema_version_above_cli(),
        );

        run(root.path(), SyncMode::Write, ImportPins::Report)
            .await
            .unwrap();

        assert!(!crate::commands::schema_compat::has_warned_about(
            root.path()
        ));
    }

    /// A lock pinned under a newer digest contract has a newer format version.
    /// Sync refuses it before reading a pin, so an older cuenv can never
    /// re-pin the digest it does not know (#828).
    #[tokio::test]
    async fn a_lock_pinned_by_a_newer_cuenv_is_never_rewritten() {
        let root = module_importing_unpinned();
        let digest = "a".repeat(64);
        let archive = "d".repeat(64);
        let newer = cuenv_manifest::lockfile::MAXIMUM_LOCKFILE_VERSION + 1;
        let lock = PINNED_RANDOM
            .replace("%DIGEST%", &digest)
            .replace("%ARCHIVE%", &archive)
            .replace("version = 5\n", &format!("version = {newer}\n"));
        std::fs::write(root.path().join("cuenv.lock"), &lock).unwrap();

        for mode in [SyncMode::Write, SyncMode::DryRun, SyncMode::Check] {
            let error = run(root.path(), mode, ImportPins::Pin)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("Please upgrade cuenv"), "{error}");
        }
        let error = run(root.path(), SyncMode::Write, ImportPins::Report)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Please upgrade cuenv"), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("cuenv.lock")).unwrap(),
            lock
        );
    }

    #[test]
    fn a_lock_whose_pins_follow_the_current_contract_is_raised_once() {
        let digest = "a".repeat(64);
        let mut lockfile = Lockfile::new();
        lockfile.infrastructure_providers.insert(
            "registry.terraform.io/hashicorp/random".to_string(),
            cuenv_manifest::lockfile::LockedInfrastructureProvider {
                version: "3.9.1".into(),
                schema_digest: format!("sha256:{digest}"),
                platforms: std::collections::BTreeMap::from([(
                    "linux_amd64".to_string(),
                    format!("sha256:{digest}"),
                )]),
            },
        );
        lockfile.version = cuenv_manifest::lockfile::INFRASTRUCTURE_PROVIDERS_LOCKFILE_VERSION;

        let raised = raised(&lockfile).unwrap();

        assert_eq!(
            raised.version,
            cuenv_manifest::lockfile::INFRASTRUCTURE_DIGEST_CONTRACT_LOCKFILE_VERSION
        );
        assert!(super::raised(&raised).is_none());
    }

    #[test]
    fn a_digest_drift_names_sync_infrastructure_and_never_provider_add() {
        let error = digest_drift_error(&SchemaDigestDrift {
            source: "registry.terraform.io/hashicorp/random",
            version: "3.9.1",
            reported: "sha256:new",
            pinned: "sha256:old",
        });

        assert!(error.message().contains("reports schema sha256:new"));
        let help = error.help().unwrap_or_default();
        assert!(help.contains("`cuenv sync infrastructure`"), "{help}");
        assert!(help.contains("upgrade cuenv"), "{help}");
        assert!(!help.contains("provider add"), "{help}");
        assert!(!error.message().contains("provider add"));
    }
}
