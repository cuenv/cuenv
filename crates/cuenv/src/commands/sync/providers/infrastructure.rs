//! Infrastructure sync provider: regenerates the CUE types of every
//! infrastructure provider `cuenv.lock` pins.
//!
//! It reads `cuenv.lock` and the import declarations of the module's CUE
//! files, never an evaluation, so it can restore generated packages the
//! project imports but that are missing. Each pinned release is installed
//! (requiring the pinned archive), its schema must still have the pinned
//! digest, and its types are rendered into `cue.mod/gen`. A provider the CUE
//! imports but the lockfile does not pin is pinned at its newest stable
//! release when [`ImportPins::Pin`] is asked for, and reported otherwise.

use async_trait::async_trait;
use cuenv_core::Result;
use cuenv_infrastructure::registry::ProviderSource;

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
    let lockfile = module.lockfile()?;
    let mut lines = Vec::new();
    let mut out_of_date = Vec::new();
    let mut unpinned = types::unpinned_imports(&module, &lockfile);
    let patterns = types::gitignore_patterns(&lockfile)?;
    if types::sync_gitignore(&module, &patterns, &request.options.mode)? {
        match request.options.mode {
            SyncMode::Write => lines.push(".gitignore: updated".to_string()),
            SyncMode::DryRun => lines.push("Would update .gitignore".to_string()),
            SyncMode::Check => {
                out_of_date.push(".gitignore section `cuenv infrastructure`".to_string());
            }
        }
    }
    if lockfile.infrastructure_providers.is_empty() {
        lines.push("No infrastructure providers are pinned in cuenv.lock.".to_string());
    }
    for (source_text, pin) in &lockfile.infrastructure_providers {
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
        lines.extend(
            generated
                .warnings
                .iter()
                .map(|warning| format!("warning: {source}: {warning}")),
        );
        let generated = generated.types;
        if generated.schema_digest != pin.schema_digest {
            return Err(CliError::config_with_help(
                format!(
                    "{source} {} reports schema {}, but cuenv.lock pins {}",
                    pin.version, generated.schema_digest, pin.schema_digest
                ),
                format!(
                    "The schema digest differs from the pin. This can follow a provider schema \
                     change or a cuenv digest update, including data source support. Run `cuenv \
                     infrastructure provider add {source}@{}` to regenerate and pin the types again.",
                    pin.version
                ),
            ));
        }
        let differences = types::differences(&module, &generated)?;
        if differences.is_empty() {
            lines.push(format!("{source} {}: up to date", pin.version));
            continue;
        }
        let summary = format!(
            "{source} {}: {} file(s) to write, {} to remove",
            pin.version,
            differences.changed.len(),
            differences.removed.len()
        );
        match request.options.mode {
            SyncMode::Write => {
                types::write(&module, &generated)?;
                lines.push(format!(
                    "{source} {}: wrote {}",
                    pin.version,
                    generated.directory.display()
                ));
            }
            SyncMode::DryRun => lines.push(format!("Would update {summary}")),
            SyncMode::Check => {
                out_of_date.push(summary);
                for path in differences.changed.iter().chain(&differences.removed) {
                    out_of_date.push(format!("  {}", path.display()));
                }
            }
        }
    }
    if pins == ImportPins::Pin && !unpinned.is_empty() {
        match request.options.mode {
            SyncMode::Write => {
                for provider in &unpinned {
                    lines.push(pin_import(&module, provider).await?);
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
}
