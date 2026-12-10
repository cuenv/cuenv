//! Sync provider implementations.

mod ci;
mod codegen;
mod git_hooks;
pub mod infrastructure;
mod lock;
pub mod rules;
mod scripts;
mod vcs;
pub use vcs::gitignore_paths_from_lockfile as vcs_gitignore_paths;

use ci::CiSyncProvider;
use codegen::CodegenSyncProvider;
use git_hooks::GitHooksSyncProvider;
use infrastructure::InfrastructureSyncProvider;
use lock::LockSyncProvider;
use rules::RulesSyncProvider;
use scripts::ScriptsSyncProvider;
use vcs::VcsSyncProvider;

use super::registry::SyncRegistry;

/// Create the default registry with all built-in providers.
#[must_use]
pub fn default_registry() -> SyncRegistry {
    let mut registry = SyncRegistry::new();
    // First: it rewrites a file the other providers evaluate.
    registry.register(ScriptsSyncProvider);
    // Next: it writes the provider types in `cue.mod/gen` that the providers
    // below evaluate with the module.
    registry.register(InfrastructureSyncProvider);
    registry.register(CodegenSyncProvider);
    registry.register(CiSyncProvider);
    registry.register(RulesSyncProvider);
    registry.register(VcsSyncProvider);
    registry.register(LockSyncProvider);
    registry.register(GitHooksSyncProvider);
    registry
}
