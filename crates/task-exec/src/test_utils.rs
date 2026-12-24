//! Test fixture helpers for the execution-engine tests.
//!
//! Duplicated from `cuenv-core`'s `#[cfg(test)]` `test_utils` module (which
//! is invisible across crate boundaries); candidates for the shared
//! `crates/test-support` crate planned in RFC-0006 phase 7a.

use crate::{Task, TaskDependency};

/// Create a test task with dependencies and optional labels
pub fn create_task(name: &str, deps: Vec<&str>, labels: Vec<&str>) -> Task {
    Task {
        command: format!("echo {}", name),
        depends_on: deps.into_iter().map(TaskDependency::from_name).collect(),
        description: Some(format!("Test task {}", name)),
        labels: labels.into_iter().map(String::from).collect(),
        ..Default::default()
    }
}

/// An environment whose `PATH` is the host's, so tasks can spawn coreutils
/// through `sh`. A hermetic task that declares no `PATH` gets a fixed default
/// that need not resolve inside a Nix build sandbox.
pub fn host_path_environment() -> cuenv_core::environment::Environment {
    let mut environment = cuenv_core::environment::Environment::new();
    environment.set(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    environment
}

/// An executor that records results in a cache under `cache_root`, for
/// projects rooted at `workspace`.
pub fn cached_executor(
    workspace: &std::path::Path,
    cache_root: &std::path::Path,
    changed_files: crate::ChangeScope,
) -> crate::TaskExecutor {
    use cuenv_cas::{LocalActionCache, LocalCas};
    use std::sync::Arc;

    let cache = crate::cache::TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root).expect("open the test cas")),
        action_cache: Arc::new(
            LocalActionCache::open(cache_root).expect("open the test action cache"),
        ),
        vcs_hasher: Arc::new(cuenv_vcs::WalkHasher::new(workspace)),
        vcs_hasher_root: workspace.to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: std::collections::BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: cache_root.to_path_buf(),
        publisher: None,
    };
    crate::TaskExecutor::new(crate::ExecutorConfig {
        environment: host_path_environment(),
        capture_output: cuenv_core::OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cue_module_root: Some(workspace.to_path_buf()),
        cache: Some(cache),
        changed_files,
        ..crate::ExecutorConfig::default()
    })
}
