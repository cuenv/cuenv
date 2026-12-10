//! Restore the generated provider types before a command evaluates.
//!
//! `cue.mod/gen/<registry>/...` is gitignored and follows `cuenv.lock`, so a
//! fresh clone or a new branch does not have it, and every infrastructure
//! command then fails to evaluate on the first import. Tasks restore it
//! through automatic sync before the module is first evaluated; this does
//! the same for `cuenv infrastructure`, which evaluates the module itself.
//!
//! Generation reads the lock and the import declarations of the module's CUE
//! files, never an evaluation, and only for providers the lock pins at an
//! exact, hash-verified release. It starts them with an isolated
//! environment, so none of the project's variables, which
//! `allowInfrastructure` decides about, reach a provider here. It never
//! changes the lock.

use std::path::Path;

use super::types::{self, Module};
use crate::cli::CliError;
use crate::commands::CommandExecutor;
use crate::commands::autosync::AutoSyncMode;

/// What a run needs to restore the types of the module containing `path`.
pub(super) struct Restore<'restore> {
    /// The project directory the command was given.
    pub(super) path: &'restore Path,
    /// The CUE package of the project.
    pub(super) package: &'restore str,
    /// What this process may write on its own.
    pub(super) mode: AutoSyncMode,
}

impl Restore<'_> {
    /// Regenerate the types of every pinned provider when they are missing or
    /// stale, once the module is known to be one that pins providers.
    ///
    /// # Errors
    ///
    /// Returns an error when a pinned provider that the module's CUE files
    /// import still has no generated types, naming `cuenv sync
    /// infrastructure`. Nothing else fails here: a module without a lock or a
    /// pin, an unreadable lock, or a failed regeneration is left to the
    /// command's own evaluation to report.
    pub(super) async fn run(&self) -> Result<(), CliError> {
        let Ok(module) = Module::containing(self.path) else {
            return Ok(());
        };
        let Ok(lockfile) = module.lockfile() else {
            return Ok(());
        };
        if lockfile.infrastructure_providers.is_empty() {
            return Ok(());
        }
        if self.mode == AutoSyncMode::Write {
            let root = module.root.clone();
            let package = self.package.to_string();
            // Automatic sync blocks on its own runtime thread.
            let _ = tokio::task::spawn_blocking(move || {
                CommandExecutor::new(package).autosync_infrastructure(&root);
            })
            .await;
        }
        let missing = types::missing_provider_types(&module, &lockfile);
        if missing.is_empty() {
            return Ok(());
        }
        let imports = missing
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
        Err(CliError::config_with_help(
            format!(
                "the generated types of these infrastructure providers are missing:\n{imports}"
            ),
            "Run `cuenv sync infrastructure` to generate them from cuenv.lock; they are not \
             committed. Automatic sync does it before the first evaluation outside CI, and is \
             off in CI and with `CUENV_AUTOSYNC=0`.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "registry.terraform.io/hashicorp/random";

    /// Whether the project's `env.cue` imports the provider it pins.
    #[derive(Clone, Copy)]
    enum Imports {
        Provider,
        Nothing,
    }

    /// A module that pins `random`.
    fn module(imports: Imports) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
        std::fs::write(
            root.path().join("cue.mod/module.cue"),
            "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
        )
        .unwrap();
        let digest = "a".repeat(64);
        std::fs::write(
            root.path().join("cuenv.lock"),
            format!(
                "version = 6\n[infrastructure_providers.\"{SOURCE}\"]\nversion = \"3.9.1\"\nschema_digest = \"sha256:{digest}\"\n[infrastructure_providers.\"{SOURCE}\".platforms]\nlinux_amd64 = \"sha256:{digest}\"\n"
            ),
        )
        .unwrap();
        let import = match imports {
            Imports::Provider => format!("import \"{SOURCE}/resources/random_id\"\n"),
            Imports::Nothing => String::new(),
        };
        std::fs::write(
            root.path().join("env.cue"),
            format!("package cuenv\n{import}"),
        )
        .unwrap();
        root
    }

    async fn restore(root: &Path, mode: AutoSyncMode) -> Result<(), CliError> {
        Restore {
            path: root,
            package: "cuenv",
            mode,
        }
        .run()
        .await
    }

    /// Where automatic sync is off (CI, `CUENV_AUTOSYNC=0`), a project that
    /// imports a pinned provider whose types were never generated says how to
    /// generate them, instead of failing on a withheld evaluation error.
    #[tokio::test]
    async fn missing_types_name_the_command_that_generates_them() {
        let root = module(Imports::Provider);

        for mode in [AutoSyncMode::Check, AutoSyncMode::Off] {
            let error = restore(root.path(), mode).await.unwrap_err();

            assert!(error.message().contains(SOURCE), "{}", error.message());
            assert!(error.message().contains("imported by env.cue"));
            assert!(
                error
                    .help()
                    .is_some_and(|help| help.contains("`cuenv sync infrastructure`")),
                "{:?}",
                error.help()
            );
        }
    }

    #[tokio::test]
    async fn generated_types_on_disk_are_not_missing() {
        let root = module(Imports::Provider);
        let provider = root
            .path()
            .join("cue.mod/gen/registry.terraform.io/hashicorp/random");
        std::fs::create_dir_all(&provider).unwrap();
        std::fs::write(provider.join("provider.cue"), "package random_provider\n").unwrap();

        restore(root.path(), AutoSyncMode::Check).await.unwrap();
    }

    /// A module may pin providers the project in front of it does not import:
    /// their missing types stop nothing.
    #[tokio::test]
    async fn types_nothing_imports_are_not_missing() {
        restore(module(Imports::Nothing).path(), AutoSyncMode::Off)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_module_without_a_lock_is_left_to_evaluation() {
        let root = module(Imports::Provider);
        std::fs::remove_file(root.path().join("cuenv.lock")).unwrap();

        restore(root.path(), AutoSyncMode::Check).await.unwrap();
    }
}
