//! The task cache a run uses: where it lives, whether it is enabled, and the
//! runtime identity its keys include.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cache::TaskCacheConfig;
use cuenv_core::lockfile::{LOCKFILE_NAME, LockedRuntime, Lockfile};
use cuenv_core::manifest::Runtime;
use cuenv_core::tasks::TaskCacheMode;

use super::remote_cache;

/// Resolve the on-disk root for the local CAS + action cache.
///
/// This is [`cuenv_core::paths::cache_dir`], the one cache root every part of
/// cuenv shares: `$CUENV_CACHE_DIR` (made absolute), else the platform cache
/// directory plus `cuenv`. Only when the platform has no cache directory does
/// the cache live in `<project>/.cuenv-cache`.
#[must_use]
pub fn resolve_cache_root(project_root: &Path) -> PathBuf {
    cuenv_core::paths::cache_dir().unwrap_or_else(|_| project_root.join(".cuenv-cache"))
}

/// Everything `build_task_cache` needs that is not the cache's own settings.
pub struct TaskCacheContext<'context> {
    /// Root of the project whose task is running.
    pub project_root: &'context Path,
    /// Root of the VCS workspace, which every input is hashed below.
    pub hasher_root: &'context Path,
    /// Runtime identity folded into every action key.
    pub runtime_identity: RuntimeCacheIdentity,
}

/// Remote cache authorization for a run's cache.
pub enum CacheRemote<'config> {
    /// Use project and process configuration.
    Configured(Option<&'config cuenv_core::manifest::Cache>),
    /// Use only the local store, ignoring process remote overrides.
    LocalOnly,
}

/// Construct the [`TaskCacheConfig`] used by the executor.
///
/// Returns `None` if the local CAS or action cache cannot be opened (e.g.
/// permissions). In that case the executor falls back to the no-cache code
/// path so the user's command still works — degraded, not broken.
pub async fn build_task_cache(
    context: TaskCacheContext<'_>,
    remote: CacheRemote<'_>,
) -> Option<TaskCacheConfig> {
    let TaskCacheContext {
        project_root,
        hasher_root,
        runtime_identity,
    } = context;
    let cache_override = cache_override();
    let cache_off = cache_override == CacheOverride::Off;
    if cache_off {
        tracing::debug!(
            "task result cache disabled by CUENV_CACHE=off; input isolation remains enabled"
        );
    }

    let root = resolve_cache_root(project_root);
    let cas = match cuenv_cas::LocalCas::open(&root) {
        Ok(c) => Arc::new(c) as Arc<dyn cuenv_cas::Cas>,
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "task cache disabled: cannot open CAS");
            return None;
        }
    };
    let action_cache = match cuenv_cas::LocalActionCache::open(&root) {
        Ok(ac) => Arc::new(ac) as Arc<dyn cuenv_cas::ActionCache>,
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "task cache disabled: cannot open action cache");
            return None;
        }
    };
    // Stack a remote cache behind the local one when configured. Every
    // failure in here degrades to local-only: a cache is an optimization, so
    // an unreachable server should make a build slower, not broken.
    let project_limits = match &remote {
        CacheRemote::Configured(Some(config)) => config.local.clone(),
        CacheRemote::Configured(None) | CacheRemote::LocalOnly => None,
    };
    let layers = match remote {
        CacheRemote::Configured(config) if !cache_off => {
            remote_cache::build(config, cas, action_cache).await
        }
        _ => remote_cache::CacheLayers {
            cas,
            action_cache,
            publisher: None,
        },
    };

    // Rooted at the VCS workspace, not the project: a task may declare an
    // input in a sibling CUE module, and a hasher that cannot see outside its
    // own module can only answer such a reference by declining to cache.
    // Patterns are prefixed with each project's workspace-relative path before
    // they reach the walker, so this widens what is reachable without widening
    // what is walked.
    // The store — and the exec roots materialized inside it — may sit inside
    // the workspace (`<project>/.cuenv-cache`, or `CUENV_CACHE_DIR` pointed
    // at the checkout). Its contents are never anyone's inputs.
    let vcs_hasher = Arc::new(cuenv_vcs::WalkHasher::new(hasher_root).excluding(&root))
        as Arc<dyn cuenv_vcs::VcsHasher>;
    // The command that is running cleans this cache up once it has finished,
    // if a size or age limit is set (`cache_budget::run_noted`).
    super::cache_budget::note_cache_use(&root, project_limits.as_ref());
    Some(TaskCacheConfig {
        cas: layers.cas,
        action_cache: layers.action_cache,
        vcs_hasher,
        vcs_hasher_root: hasher_root.to_path_buf(),
        cache_root: root,
        // A reference to another project is resolved by the task scope into
        // module-relative paths before a task reaches the cache.
        action_semantics_version: cuenv_cas::ACTION_SEMANTICS_VERSION,
        runtime_identity_properties: runtime_identity.properties,
        cache_disabled_reason: if cache_off {
            Some("disabled by CUENV_CACHE=off".to_string())
        } else {
            runtime_identity.cache_disabled_reason
        },
        project_runtime: runtime_identity.runtime,
        secret_salt: secret_cache_salt(),
        mode_override: match cache_override {
            CacheOverride::None | CacheOverride::Off => None,
            CacheOverride::ReadOnly => Some(TaskCacheMode::Read),
            CacheOverride::WriteOnly => Some(TaskCacheMode::Write),
        },
        publisher: layers.publisher,
    })
}

/// How `CUENV_CACHE` overrides the per-task cache policy for a whole run.
///
/// Without this the only way to bust a bad entry is editing CUE, which is a
/// poor answer when a cache is misbehaving and you want to know whether the
/// cache is the reason. moon has `MOON_CACHE` for the same purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheOverride {
    /// Honour each task's declared policy.
    None,
    /// Ignore the cache entirely for this run.
    Off,
    /// Read existing entries but record nothing.
    ReadOnly,
    /// Ignore existing entries but record fresh ones — the way to refresh a
    /// poisoned entry without discarding the whole store.
    WriteOnly,
}

/// Parse `CUENV_CACHE`.
///
/// Accepts `off`/`false`/`0`, `read`, `write`, and `read-write`/`on`/`true`.
/// An unrecognised value warns and is ignored rather than failing the run: a
/// typo in an environment variable should not stop a build.
fn cache_override() -> CacheOverride {
    let Ok(raw) = std::env::var("CUENV_CACHE") else {
        return CacheOverride::None;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "false" | "0" | "none" => CacheOverride::Off,
        "read" | "read-only" => CacheOverride::ReadOnly,
        "write" | "write-only" => CacheOverride::WriteOnly,
        // Empty and the explicit "on" spellings both mean "leave each task's
        // declared policy alone".
        "" | "read-write" | "rw" | "on" | "true" | "1" => CacheOverride::None,
        other => {
            tracing::warn!(
                value = other,
                "ignoring unrecognised CUENV_CACHE; expected off, read, write or read-write"
            );
            CacheOverride::None
        }
    }
}

/// Salt used to fingerprint secret-derived environment values into action
/// keys.
///
/// Read from `CUENV_SECRET_SALT`, the same variable the CI secret pipeline
/// already uses. An empty value counts as unset: an empty salt would make
/// fingerprints trivially reversible by anyone who can read the store.
fn secret_cache_salt() -> Option<String> {
    std::env::var("CUENV_SECRET_SALT")
        .ok()
        .filter(|salt| !salt.is_empty())
}

/// The cache of a run, keyed with the runtime identity of another of its
/// projects: a task run as a dependency keys its results as its own project
/// does.
pub fn local_dependency_cache(
    cache: &TaskCacheConfig,
    identity: RuntimeCacheIdentity,
) -> Option<TaskCacheConfig> {
    let mut cache = cache.clone();
    let local = (|| {
        Ok::<_, cuenv_cas::Error>((
            cuenv_cas::LocalCas::open(&cache.cache_root)?,
            cuenv_cas::LocalActionCache::open(&cache.cache_root)?,
        ))
    })();
    let (cas, action_cache) = match local {
        Ok(stores) => stores,
        Err(error) => {
            tracing::warn!(%error, "cannot open local cache for dependency project");
            return None;
        }
    };
    cache.cas = Arc::new(cas);
    cache.action_cache = Arc::new(action_cache);
    cache.publisher = None;
    cache.runtime_identity_properties = identity.properties;
    cache.project_runtime = identity.runtime;
    if cache_override() != CacheOverride::Off {
        cache.cache_disabled_reason = identity.cache_disabled_reason;
    }
    Some(cache)
}

/// Runtime metadata that affects every action key.
#[derive(Debug, Clone, Default)]
pub struct RuntimeCacheIdentity {
    properties: BTreeMap<String, String>,
    /// Why this runtime cannot be keyed reliably.
    pub cache_disabled_reason: Option<String>,
    /// The runtime the identity is of.
    runtime: Option<Runtime>,
}

/// Resolve pinned runtime identity relative to its declaring module.
#[must_use]
pub fn resolve_runtime_cache_identity(
    module_root: &Path,
    project_root: &Path,
    runtime: Option<&Runtime>,
) -> RuntimeCacheIdentity {
    let mut identity = RuntimeCacheIdentity {
        runtime: runtime.cloned(),
        ..RuntimeCacheIdentity::default()
    };
    let Some(runtime) = runtime else {
        return identity;
    };

    match runtime {
        Runtime::Nix(nix_runtime) => {
            identity
                .properties
                .insert("runtime.kind".to_string(), "nix".to_string());

            let lockfile_path = module_root.join(LOCKFILE_NAME);
            let lockfile = match Lockfile::load(&lockfile_path) {
                Ok(Some(lockfile)) => lockfile,
                Ok(None) => {
                    identity.cache_disabled_reason = Some(format!(
                        "runtime is nix but {} is missing",
                        lockfile_path.display()
                    ));
                    return identity;
                }
                Err(e) => {
                    identity.cache_disabled_reason = Some(format!(
                        "runtime is nix but {} could not be read: {}",
                        lockfile_path.display(),
                        e
                    ));
                    return identity;
                }
            };

            let project_path = project_root
                .strip_prefix(module_root)
                .ok()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let project_key = project_path.to_string_lossy().into_owned();
            let Some(locked_runtime) = lockfile.find_runtime(&project_key) else {
                identity.cache_disabled_reason = Some(format!(
                    "runtime is nix but lockfile has no runtime entry for project '{}'",
                    project_key
                ));
                return identity;
            };

            let LockedRuntime::Nix(locked_nix) = locked_runtime;

            if locked_nix.flake != nix_runtime.flake || locked_nix.output != nix_runtime.output {
                identity.cache_disabled_reason = Some(format!(
                    "runtime lock mismatch for project '{}': expected flake='{}' output='{}', got flake='{}' output='{}'",
                    project_key,
                    nix_runtime.flake,
                    nix_runtime.output.as_deref().unwrap_or(""),
                    locked_nix.flake,
                    locked_nix.output.as_deref().unwrap_or("")
                ));
                return identity;
            }

            identity
                .properties
                .insert("runtime.nix.digest".to_string(), locked_nix.digest.clone());
            identity
                .properties
                .insert("runtime.nix.flake".to_string(), locked_nix.flake.clone());
            if let Some(output) = &locked_nix.output {
                identity
                    .properties
                    .insert("runtime.nix.output".to_string(), output.clone());
            }
            identity.properties.insert(
                "runtime.nix.lockfile".to_string(),
                locked_nix.lockfile.clone(),
            );
        }
        Runtime::Devenv(_) => {
            identity
                .properties
                .insert("runtime.kind".to_string(), "devenv".to_string());
        }
        Runtime::Container(_) => {
            identity
                .properties
                .insert("runtime.kind".to_string(), "container".to_string());
        }
        Runtime::Oci(_) => {
            identity
                .properties
                .insert("runtime.kind".to_string(), "oci".to_string());
        }
        Runtime::Tools(_) => {
            identity
                .properties
                .insert("runtime.kind".to_string(), "tools".to_string());
        }
    }
    identity
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The task cache, the hermetic homes and `cuenv cache` must all name the
    /// same directory, however `CUENV_CACHE_DIR` is spelled.
    #[test]
    fn a_relative_cache_override_names_one_directory_everywhere() {
        temp_env::with_var("CUENV_CACHE_DIR", Some("relative-cache"), || {
            let shared = cuenv_core::paths::cache_dir().expect("a cache directory");
            assert!(
                shared.is_absolute(),
                "the shared cache directory must be absolute: {}",
                shared.display()
            );
            assert_eq!(resolve_cache_root(Path::new("/project")), shared);
        });
    }

    #[test]
    fn without_an_override_the_task_cache_lives_in_the_shared_cache_directory() {
        temp_env::with_var_unset("CUENV_CACHE_DIR", || {
            let shared = cuenv_core::paths::cache_dir().expect("a cache directory");
            assert_eq!(resolve_cache_root(Path::new("/project")), shared);
        });
    }

    #[test]
    fn an_empty_override_is_ignored() {
        temp_env::with_vars([("CUENV_CACHE_DIR", Some(""))], || {
            let shared = cuenv_core::paths::cache_dir().expect("a cache directory");
            assert!(shared.ends_with("cuenv"), "{}", shared.display());
            assert_eq!(resolve_cache_root(Path::new("/project")), shared);
        });
    }
}
