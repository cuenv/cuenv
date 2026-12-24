//! Keep generated files in step with their sources on every command.
//!
//! The first time a command evaluates a project, cuenv:
//!
//! - rewrites `scripts.gen.cue` when the files of its `scriptDirs` changed,
//!   then evaluates the project again, so `scripts.<name>` always names the
//!   scripts on disk;
//! - resyncs codegen outputs and `.rules.cue` outputs whose sources changed
//!   since it last wrote them, judged by fingerprints in
//!   `.cuenv/autosync.json`, so an unchanged project costs a few `stat`
//!   calls;
//! - regenerates the infrastructure provider types in `cue.mod/gen` before
//!   the module is first evaluated, when `cuenv.lock`, the cuenv version or a
//!   generated provider file changed since it last did, so a module that
//!   imports them never fails to evaluate because they are missing or were
//!   rendered by an older cuenv.
//!
//! `scripts.gen.cue` is not committed: it is written, and kept out of git by a
//! managed `.gitignore` section, in CI as well. Everything else is written
//! outside CI only. `CUENV_AUTOSYNC=0` turns all of it off, and `cuenv sync`, whose `--check`
//! must see the files as they are, never syncs on its own.

mod store;

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cuenv_core::Result;
use cuenv_core::lockfile::{LOCKFILE_NAME, Lockfile};
use cuenv_core::manifest::Project;
use cuenv_core::scripts::{self, Drift};
use cuenv_infrastructure::cue_types;
use cuenv_infrastructure::registry::ProviderSource;
use serde_json::Value;

use super::CommandExecutor;
use super::sync::functions::{CodegenSyncOptions, CodegenSyncRequest, execute_sync_codegen};
use store::{CodegenPrint, digest};
pub use store::{FileStamp, InfrastructurePrint, RulesPrint, Store, stamps};

/// What this process does about generated files on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoSyncMode {
    /// Rewrite what drifted.
    Write,
    /// Write only `scripts.gen.cue`.
    Check,
    /// Leave generated files alone.
    Off,
}

impl AutoSyncMode {
    /// `Check` in CI, `Off` when `CUENV_AUTOSYNC` is `0` or `false`, else
    /// `Write`.
    pub fn from_environment() -> Self {
        let disabled = std::env::var("CUENV_AUTOSYNC").is_ok_and(|value| {
            let value = value.trim();
            value == "0" || value.eq_ignore_ascii_case("false")
        });
        let ci = std::env::var("CI").is_ok_and(|value| {
            let value = value.trim();
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        });
        if disabled {
            Self::Off
        } else if ci {
            Self::Check
        } else {
            Self::Write
        }
    }
}

/// Per-process autosync state: the mode and the paths already synced.
#[derive(Debug)]
pub struct AutoSync {
    mode: Mutex<AutoSyncMode>,
    synced: Mutex<HashSet<PathBuf>>,
    rules_synced: Mutex<bool>,
    infra_check_active: Mutex<bool>,
}

impl Default for AutoSync {
    fn default() -> Self {
        Self {
            // Unit tests evaluate fixtures, examples and this repository;
            // none of them may be rewritten by it.
            mode: Mutex::new(if cfg!(test) {
                AutoSyncMode::Off
            } else {
                AutoSyncMode::from_environment()
            }),
            synced: Mutex::new(HashSet::new()),
            rules_synced: Mutex::new(false),
            infra_check_active: Mutex::new(true),
        }
    }
}

impl AutoSync {
    /// Leave generated files alone for the rest of the process.
    pub fn disable(&self) {
        if let Ok(mut mode) = self.mode.lock() {
            *mode = AutoSyncMode::Off;
        }
    }

    /// Write only `scripts.gen.cue` for the rest of the process, unless
    /// automatic sync is off.
    pub fn scripts_only(&self) {
        if let Ok(mut mode) = self.mode.lock()
            && *mode != AutoSyncMode::Off
        {
            *mode = AutoSyncMode::Check;
        }
    }

    /// Skip the ordinary-command infrastructure-types check for the rest of
    /// the process. `cuenv sync` restores a project's own types itself, in
    /// whichever of its steps runs the regeneration; the read-only check,
    /// which only ever refuses and never restores anything, must not block
    /// an earlier step (reading CI config, say) that runs first in the same
    /// invocation and would otherwise see the types as still missing.
    pub fn skip_infrastructure_check(&self) {
        if let Ok(mut active) = self.infra_check_active.lock() {
            *active = false;
        }
    }

    fn mode(&self) -> AutoSyncMode {
        self.mode.lock().map_or(AutoSyncMode::Off, |mode| *mode)
    }

    fn infrastructure_check_active(&self) -> bool {
        self.infra_check_active.lock().is_ok_and(|active| *active)
    }

    /// True the first time `path` is claimed in this process, unless off.
    fn claim(&self, path: &Path) -> bool {
        self.mode() != AutoSyncMode::Off
            && self
                .synced
                .lock()
                .is_ok_and(|mut synced| synced.insert(path.to_path_buf()))
    }

    fn claim_rules(&self) -> bool {
        self.mode() == AutoSyncMode::Write
            && self.rules_synced.lock().is_ok_and(|mut done| {
                let first = !*done;
                *done = true;
                first
            })
    }
}

/// Whether syncing changed a file CUE evaluates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Evaluated {
    /// The evaluation still holds.
    Current,
    /// `scripts.gen.cue` was rewritten; the project must be evaluated again.
    Stale,
}

/// What `scripts.gen.cue` holds right now, as a value to compare within this
/// process: its length and a hash of its bytes, or `None` when there is none.
///
/// A command takes this before it evaluates a project and again after
/// syncing. A difference means another process published the file while this
/// one was evaluating, so the value it holds was computed without it.
pub(super) fn generated_print(project_dir: &Path) -> Option<(usize, u64)> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(scripts::generated_path(project_dir)).ok()?;
    let mut hasher = std::hash::DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some((bytes.len(), hasher.finish()))
}

impl CommandExecutor {
    /// Regenerate the infrastructure provider types of the module at
    /// `module_root` when `cuenv.lock` pins providers and the generated files
    /// are missing or older than the lockfile or this cuenv, once per
    /// process. Call it before the module is first evaluated: CUE
    /// evaluates the generated packages with every project that imports them.
    ///
    /// Writes only `cue.mod/gen` and the `cuenv infrastructure` section of
    /// `.gitignore`, never in CI or with `CUENV_AUTOSYNC=0`. A failure is
    /// reported and the command goes on to its own evaluation error.
    pub(super) fn autosync_infrastructure(&self, module_root: &Path) {
        if self.autosync.mode() != AutoSyncMode::Write
            || !module_root.join(LOCKFILE_NAME).is_file()
            || !self
                .autosync
                .claim(&module_root.join("cue.mod").join("gen"))
        {
            return;
        }
        report(self.sync_infrastructure(module_root));
    }

    /// Refuse to evaluate `scope` of the module at `module_root` when an
    /// imported provider has no pin in `cuenv.lock`, or a pinned, imported
    /// provider's generated types are missing or were generated from a
    /// different version or schema, instead of downloading and running a
    /// provider to fix it: an ordinary command never reaches the network on
    /// its own. Only `cuenv sync`, `cuenv infrastructure init` and other
    /// `cuenv infrastructure` commands do that.
    ///
    /// Once per process per `scope`. Reads the lock and the files on disk
    /// only, so a module that imports nothing, or whose types are current,
    /// costs a few `stat`/read calls.
    ///
    /// # Errors
    ///
    /// Returns an error naming the imports to pin or regenerate, and
    /// `cuenv sync`.
    pub(super) fn ensure_infrastructure_types_current(
        &self,
        module_root: &Path,
        scope: super::infrastructure::types::ImportScope<'_>,
    ) -> Result<()> {
        // Namespaced so this never collides with `autosync()`'s own claim of
        // the same directory for `scripts.gen.cue`: the two track unrelated
        // once-per-process operations, and sharing a plain directory path as
        // the claim key let whichever ran first silently skip the other.
        let claim_key = match scope {
            super::infrastructure::types::ImportScope::Directory(dir) => {
                dir.join(".infrastructure-import-check")
            }
            super::infrastructure::types::ImportScope::Module => module_root
                .join("cue.mod")
                .join("gen")
                .join(".infrastructure-import-check"),
        };
        if self.autosync.mode() == AutoSyncMode::Off
            || !self.autosync.infrastructure_check_active()
            || !module_root.join(LOCKFILE_NAME).is_file()
            || !self.autosync.claim(&claim_key)
        {
            return Ok(());
        }
        let lockfile = Lockfile::load(&module_root.join(LOCKFILE_NAME))
            .ok()
            .flatten()
            .unwrap_or_default();
        if lockfile.infrastructure_providers.is_empty() {
            return Ok(());
        }
        let module = super::infrastructure::types::Module {
            root: module_root.to_path_buf(),
        };
        let status = super::infrastructure::types::import_status(&module, scope, &lockfile);
        if status.is_current() {
            return Ok(());
        }
        Err(out_of_date_error(&status))
    }

    fn sync_infrastructure(&self, module_root: &Path) -> Result<()> {
        let Some(mut store) = Store::open(module_root) else {
            return Ok(());
        };
        let key = module_root.display().to_string();
        let version = env!("CARGO_PKG_VERSION");
        if infrastructure_is_current(store.prints.infrastructure.get(&key), version) {
            return Ok(());
        }

        let package = self.package().to_string();
        let options = super::sync::SyncOptions::default();
        let output = block_on(
            super::sync::providers::infrastructure::InfrastructureSyncProvider::restore(
                super::sync::provider::SyncRequest {
                    path: module_root,
                    package: &package,
                    options: &options,
                    scope: super::sync::SyncScope::Path,
                    executor: self,
                },
                // Automatic sync runs before ordinary commands: it never
                // reaches the registry to choose a version.
                super::sync::providers::infrastructure::ImportPins::Report,
            ),
        )??;
        if output.had_error {
            return Err(cuenv_core::Error::configuration(output.output));
        }
        if output.output.contains(": wrote ") {
            cuenv_events::emit_stderr!("cuenv: regenerated infrastructure provider types");
        }
        let files = infrastructure_files(module_root);
        store.prints.infrastructure.insert(
            key,
            InfrastructurePrint {
                cuenv_version: version.to_string(),
                files: stamps(files.iter().map(PathBuf::as_path)),
            },
        );
        store.save();
        Ok(())
    }

    /// Sync the generated files of the project at `project_dir` (canonical),
    /// once per process, from its evaluated `value`.
    ///
    /// Must be called without holding a module lock: codegen reads the
    /// project through [`CommandExecutor::module`]. Only a stale
    /// `scripts.gen.cue` in CI fails; any other failure is reported and the
    /// command goes on.
    ///
    /// # Errors
    ///
    /// Returns an error in CI when `scripts.gen.cue` does not list the
    /// project's scripts.
    pub(super) fn autosync(
        &self,
        module_root: &Path,
        project_dir: &Path,
        value: Option<&Value>,
    ) -> Result<Evaluated> {
        if !self.autosync.claim(project_dir) {
            return Ok(Evaluated::Current);
        }
        let evaluated = match value {
            Some(value) => self.sync_scripts(project_dir, value)?,
            None => Evaluated::Current,
        };
        if self.autosync.mode() == AutoSyncMode::Write && evaluated == Evaluated::Current {
            report(self.autosync_codegen(module_root, project_dir));
        }
        if self.autosync.claim_rules() {
            report(super::sync::providers::rules::autosync(self, project_dir));
        }
        Ok(evaluated)
    }

    /// Bring `scripts.gen.cue` in line with the project's `scriptDirs`.
    fn sync_scripts(&self, project_dir: &Path, value: &Value) -> Result<Evaluated> {
        let directories = scripts::directories(value);
        let (drift, scan) = scripts::drift(project_dir, directories.as_deref());
        for clash in &scan.clashes {
            cuenv_events::emit_stderr!(format!("cuenv: {clash}"));
        }
        if drift == Drift::None {
            return Ok(Evaluated::Current);
        }
        write_generated(project_dir, &self.package, written(&drift, &scan))?;
        Ok(Evaluated::Stale)
    }

    /// After an evaluation failed: rewrite each stale `scripts.gen.cue` of
    /// the project at `project_dir`, or of every project of the module at
    /// `module_root` when there is none, from its `scriptDirs` alone, so that
    /// a reference to a script added since resolves. True when a file was
    /// rewritten.
    pub(super) fn recover_scripts(&self, scope: RecoveryScope<'_>) -> bool {
        self.autosync.mode() != AutoSyncMode::Off && recover(scope, &self.package)
    }

    fn autosync_codegen(&self, module_root: &Path, project_dir: &Path) -> Result<()> {
        let Some(project) = self.project_at(module_root, project_dir) else {
            return Ok(());
        };
        let Some(codegen) = &project.codegen else {
            return Ok(());
        };
        let outputs = codegen_outputs(project_dir, codegen);
        let config = digest(&(codegen, &project.formatters));
        let key = project_dir.display().to_string();

        let Some(mut store) = Store::open(module_root) else {
            return Ok(());
        };
        let current = CodegenPrint {
            config: config.clone(),
            outputs: stamps(outputs.iter().map(PathBuf::as_path)),
        };
        if store.prints.codegen.get(&key) == Some(&current) {
            return Ok(());
        }

        let path = project_dir.display().to_string();
        let package = self.package().to_string();
        let output = block_on(execute_sync_codegen(
            CodegenSyncRequest {
                path: &path,
                package: &package,
                options: CodegenSyncOptions {
                    dry_run: cuenv_core::DryRun::No,
                    check: false,
                    diff: false,
                },
            },
            self,
        ))??;
        tracing::debug!(%output, "codegen autosync");
        let written = CodegenPrint {
            config,
            outputs: stamps(outputs.iter().map(PathBuf::as_path)),
        };
        // A project seen for the first time is synced once to learn its
        // fingerprint; only a later change is worth telling the user about.
        let seen = store.prints.codegen.contains_key(&key);
        if seen && written != current {
            cuenv_events::emit_stderr!(format!(
                "cuenv: synced codegen files of project {}",
                project.name
            ));
        }
        store.prints.codegen.insert(key, written);
        store.save();
        Ok(())
    }

    /// The project evaluated at `project_dir`, if it is one.
    fn project_at(&self, module_root: &Path, project_dir: &Path) -> Option<Project> {
        let module = self.module(project_dir).ok()?;
        let relative = super::relative_path_from_root(module_root, project_dir);
        module.get(&relative)?.deserialize().ok()
    }
}

/// Write the generated scripts file of a project for `scan`, or remove it
/// when there is no scan, as for a project that no longer declares
/// `scriptDirs`.
///
/// # Errors
///
/// Returns an error when the file cannot be written or removed.
pub fn write_generated(
    project_dir: &Path,
    package: &str,
    scan: Option<&scripts::Scan>,
) -> Result<()> {
    let path = scripts::generated_path(project_dir);
    match scan {
        None => std::fs::remove_file(&path)
            .map_err(|error| cuenv_core::Error::io_with_path("remove", path.clone(), error))?,
        Some(scan) => {
            let existing = std::fs::read_to_string(&path).ok();
            let package = existing
                .as_deref()
                .and_then(scripts::package_of)
                .unwrap_or(package);
            let text = scripts::render(package, scan);
            let dir = path.parent().unwrap_or(project_dir);
            let written = (|| -> std::io::Result<()> {
                let mut file = tempfile::NamedTempFile::new_in(dir)?;
                std::io::Write::write_all(&mut file, text.as_bytes())?;
                file.persist(&path).map_err(|error| error.error)?;
                Ok(())
            })();
            written
                .map_err(|error| cuenv_core::Error::io_with_path("write", path.clone(), error))?;
        }
    }
    cuenv_events::emit_stderr!(format!("cuenv: updated {}", relative_or_full(&path)));
    if scan.is_some() {
        report(ensure_gitignored(project_dir, &super::sync::provider::SyncMode::Write).map(|_| ()));
    }
    Ok(())
}

/// Keep `scripts.gen.cue` out of git. The pattern is one of the lines cuenv
/// needs in the module root's `.gitignore` (see `commands::gitignore`). True
/// when the file is, or would be, changed.
///
/// A copy already committed stays tracked until `git rm --cached` removes it.
///
/// # Errors
///
/// Returns an error when the `.gitignore` cannot be read or written.
pub fn ensure_gitignored(
    project_dir: &Path,
    mode: &super::sync::provider::SyncMode,
) -> Result<bool> {
    let Some(module_root) = super::env_file::find_cue_module_root(project_dir) else {
        return Ok(false);
    };
    super::gitignore::note(
        &module_root,
        "scripts",
        [scripts::GENERATED_FILE.to_string()],
    );
    super::gitignore::sync(&module_root, mode)
}

fn relative_or_full(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

/// What [`write_generated`] takes for a drift: nothing when the file is to go.
pub fn written<'scan>(drift: &Drift, scan: &'scan scripts::Scan) -> Option<&'scan scripts::Scan> {
    (*drift != Drift::Orphaned).then_some(scan)
}

/// Where [`recover`] looks for projects.
#[derive(Debug, Clone, Copy)]
pub enum RecoveryScope<'path> {
    /// The project in this canonical directory.
    Project(&'path Path),
    /// Every project of the module with this root.
    Module(&'path Path),
}

/// Rewrite each stale `scripts.gen.cue` in `scope` from the `scriptDirs` of
/// its project, read by an evaluation that exports nothing else: a
/// reference elsewhere to a script the file does not list yet cannot fail
/// it. True when a file was rewritten.
pub fn recover(scope: RecoveryScope<'_>, package: &str) -> bool {
    declared_script_dirs(scope, package)
        .into_iter()
        .map(|(project_dir, directories)| {
            let (drift, scan) = scripts::drift(&project_dir, directories.as_deref());
            drift != Drift::None
                && report_ok(write_generated(
                    &project_dir,
                    package,
                    written(&drift, &scan),
                ))
        })
        .fold(false, |any, rewritten| any | rewritten)
}

/// [`recover`] every project of the module around `start`, in CI too: the file
/// is not committed, so a runner makes it.
pub fn recover_module(start: &Path, package: &str) {
    if AutoSyncMode::from_environment() == AutoSyncMode::Off {
        return;
    }
    if let Some(module_root) = super::env_file::find_cue_module_root(start) {
        recover(RecoveryScope::Module(&module_root), package);
    }
}

/// Each project in `scope` with the `scriptDirs` it declares, evaluated
/// alone. A directory that does not evaluate even so is left out.
pub fn declared_script_dirs(
    scope: RecoveryScope<'_>,
    package: &str,
) -> Vec<(PathBuf, Option<Vec<scripts::ScriptDirectory>>)> {
    let (module_root, target) = match scope {
        RecoveryScope::Project(project_dir) => {
            let Some(root) = super::env_file::find_cue_module_root(project_dir) else {
                return Vec::new();
            };
            (root, Some(project_dir))
        }
        RecoveryScope::Module(root) => (root.to_path_buf(), None),
    };
    let options = cuengine::ModuleEvalOptions {
        recursive: target.is_none(),
        target_dir: target.map(|dir| dir.to_string_lossy().to_string()),
        export_paths: vec!["scriptDirs".to_string()],
        ..Default::default()
    };
    let evaluated =
        cuengine::evaluate_module(&module_root, package, Some(&options)).or_else(|_| {
            // A reference to `scripts` needs the generated file to exist, empty at
            // first. Seed it where a project declares `scriptDirs` and has none,
            // and take the seeds back if evaluation still fails.
            let seeded = seed_generated(
                &target.map_or_else(|| module_root.clone(), Path::to_path_buf),
                package,
            );
            if seeded.is_empty() {
                return Err(());
            }
            cuengine::evaluate_module(&module_root, package, Some(&options)).map_err(|_| {
                for file in &seeded {
                    let _ = std::fs::remove_file(file);
                }
            })
        });
    let Ok(raw) = evaluated else {
        return Vec::new();
    };
    raw.instances
        .into_iter()
        .filter(|(path, _)| raw.projects.contains(path))
        .map(|(path, value)| {
            let project_dir = match (target, path.as_str()) {
                (Some(dir), ".") => dir.to_path_buf(),
                _ => module_root.join(path),
            };
            (project_dir, scripts::directories(&value))
        })
        .collect()
}

/// Write an empty generated file beside each `.cue` file of `package` under
/// `root` that mentions `scriptDirs` where there is none, so that a reference
/// to `scripts` resolves. Returns the files written.
fn seed_generated(root: &Path, package: &str) -> Vec<PathBuf> {
    let declaration = format!("package {package}");
    let empty = scripts::render(package, &scripts::Scan::default());
    let mut seeded = Vec::new();
    let walker = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                "cue.mod" | ".git" | "target" | "node_modules"
            )
        });
    for entry in walker.filter_map(std::result::Result::ok) {
        let Some(dir) = entry.path().parent() else {
            continue;
        };
        let is_source = entry.file_type().is_file()
            && entry.path().extension().is_some_and(|ext| ext == "cue")
            && entry.file_name() != scripts::GENERATED_FILE;
        if !is_source || scripts::generated_path(dir).exists() {
            continue;
        }
        let declares = std::fs::read_to_string(entry.path()).is_ok_and(|text| {
            text.contains("scriptDirs") && text.lines().any(|line| line.trim() == declaration)
        });
        let target = scripts::generated_path(dir);
        if declares && std::fs::write(&target, &empty).is_ok() {
            seeded.push(target);
        }
    }
    seeded
}

/// Whether generated infrastructure types last synced as `print` records
/// are still what cuenv `version` would write: the same cuenv, and the
/// lockfile and every provider file unchanged. Reads only file metadata.
fn infrastructure_is_current(print: Option<&InfrastructurePrint>, version: &str) -> bool {
    print.is_some_and(|print| {
        print.cuenv_version == version && stamps(print.files.keys().map(Path::new)) == print.files
    })
}

/// The lockfile of the module at `module_root` and the provider file of
/// every provider it pins.
fn infrastructure_files(module_root: &Path) -> Vec<PathBuf> {
    let lockfile = module_root.join(LOCKFILE_NAME);
    let pinned = Lockfile::load(&lockfile).ok().flatten().unwrap_or_default();
    std::iter::once(lockfile)
        .chain(
            pinned
                .infrastructure_providers
                .keys()
                .filter_map(|source| ProviderSource::parse(source).ok())
                .filter_map(|source| cue_types::directory(&source).ok())
                .map(|directory| {
                    module_root
                        .join(directory)
                        .join(cue_types::PROVIDER_FILE_NAME)
                }),
        )
        .collect()
}

/// Every file codegen of a project writes, `.gitignore` included.
fn codegen_outputs(
    project_dir: &Path,
    codegen: &cuenv_core::manifest::CodegenConfig,
) -> Vec<PathBuf> {
    codegen
        .files
        .keys()
        .map(|file| project_dir.join(file))
        .chain(std::iter::once(project_dir.join(".gitignore")))
        .collect()
}

/// [`report`], then whether `result` was a success.
fn report_ok(result: Result<()>) -> bool {
    let ok = result.is_ok();
    report(result);
    ok
}

/// The error naming what `import_status` found, and the command to fix it.
fn out_of_date_error(status: &super::infrastructure::types::ImportStatus) -> cuenv_core::Error {
    let mut lines = Vec::new();
    for provider in &status.unpinned {
        lines.push(format!(
            "  {} (imported by {}): not pinned in cuenv.lock",
            provider.source,
            provider.imported_by.display()
        ));
    }
    for provider in &status.out_of_date {
        lines.push(format!(
            "  {} (imported by {}): generated types are missing or out of date",
            provider.source,
            provider.imported_by.display()
        ));
    }
    cuenv_core::Error::configuration(format!(
        "Infrastructure provider types need `cuenv sync`:\n{}\nRun `cuenv sync` to pin or \
         regenerate them from cuenv.lock; cuenv no longer downloads or runs a provider on an \
         ordinary command.",
        lines.join("\n")
    ))
}

/// When `error` is CUE failing to find a provider's generated package, say
/// to run `cuenv sync` instead of CUE's own "cannot find package": catches
/// an import `ensure_infrastructure_types_current`'s own-project scan
/// cannot see, indirect through a shared local package. Any other error is
/// returned unchanged; reads the lock only when the message names a
/// provider's import path, so a success or an unrelated failure costs
/// nothing extra.
pub(super) fn friendlier_missing_provider_error(
    module_root: Option<&Path>,
    error: cuenv_core::Error,
) -> cuenv_core::Error {
    let Some(module_root) = module_root else {
        return error;
    };
    let Some(path) = missing_package_path(&error.to_string()) else {
        return error;
    };
    let Some(source) = cuenv_infrastructure::cue_imports::provider_of(&path) else {
        return error;
    };
    let lockfile = Lockfile::load(&module_root.join(LOCKFILE_NAME))
        .ok()
        .flatten()
        .unwrap_or_default();
    let pinned = lockfile
        .infrastructure_providers
        .keys()
        .filter_map(|key| ProviderSource::parse(key).ok())
        .any(|pinned_source| pinned_source == source);
    let reason = if pinned {
        "generated types are missing or out of date"
    } else {
        "not pinned in cuenv.lock"
    };
    cuenv_core::Error::configuration(format!(
        "Infrastructure provider types need `cuenv sync`:\n  {source}: {reason}\nRun `cuenv \
         sync` to pin or regenerate them from cuenv.lock; cuenv no longer downloads or runs a \
         provider on an ordinary command."
    ))
}

/// The import path CUE names in a "cannot find package" error, if any.
fn missing_package_path(message: &str) -> Option<String> {
    let after = message.split_once("cannot find package \"")?.1;
    after.split_once('"').map(|(path, _)| path.to_string())
}

fn report(result: Result<()>) {
    if let Err(error) = result {
        cuenv_events::emit_stderr!(format!(
            "cuenv: generated files were not synced: {error}. Run `cuenv sync` to see why."
        ));
    }
}

/// Run a future to completion from synchronous code, inside or outside a
/// Tokio runtime, on a thread of its own.
///
/// Spawns via `Builder::spawn_scoped` rather than the panicking
/// `Scope::spawn`: under heavy system load the OS can transiently refuse a
/// new thread, and a caller resolving several futures in a row (each its own
/// call) must see that as an ordinary error, not an aborted process.
pub fn block_on<F>(future: F) -> Result<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map(|runtime| runtime.block_on(future))
            })
            .map_err(|error| cuenv_core::Error::io("spawn autosync thread", error))?
            .join()
            .map_err(|_| cuenv_core::Error::configuration("autosync thread panicked"))?
            .map_err(|error| cuenv_core::Error::io("start autosync runtime", error))
    })
}

#[cfg(test)]
#[path = "autosync_tests.rs"]
mod tests;
