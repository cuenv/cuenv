//! The [`Command`] enum: every CLI command with its parameters.

use clap_complete::Shell;
use cuenv_core::DryRun;

use super::{ci, infrastructure, query, sync};
use crate::cli::StatusFormat;

/// Represents all available CLI commands with their associated parameters.
///
/// Each variant corresponds to a subcommand in the CLI and contains
/// all the configuration needed to execute that command.
#[derive(Debug, Clone)]
pub enum Command {
    /// Display version information in the specified format.
    Version {
        /// Output format (e.g., "text", "json").
        format: String,
    },
    /// Display project information and metadata.
    Info {
        /// None = recursive (./...), Some(path) = specific directory only
        path: Option<String>,
        /// CUE package name to evaluate.
        package: String,
        /// Whether to show extended metadata.
        meta: bool,
    },
    /// Read-only inventory of what a project can run.
    Audit {
        /// None = every project the module declares, Some(path) = one project.
        path: Option<String>,
        /// CUE package name to evaluate.
        package: String,
    },
    /// List the projects or tasks of a module as JSON.
    Query(query::QueryRequest),
    /// List or recover abandoned hook reservations.
    EnvRecover {
        /// List reservations without recovering one.
        list: bool,
        /// Directory identity from the reservation listing.
        directory_key: Option<String>,
        /// Instance identity from the reservation listing.
        instance_hash: Option<String>,
        /// Run UUID from the reservation listing.
        run_id: Option<String>,
        /// The operator attests the run and descendants have stopped.
        drained: bool,
    },
    /// Print resolved environment variables.
    EnvPrint {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Output format (e.g., "text", "json", "export").
        format: String,
        /// Optional environment name to select.
        environment: Option<String>,
        /// The one consumer to print the variables of.
        consumer: Option<super::env::PrintConsumer>,
    },
    /// Load environment variables into the current shell.
    EnvLoad {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
    },
    /// Check the status of environment variables and secrets.
    EnvStatus {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Whether to wait for all secrets to become available.
        wait: bool,
        /// Timeout in seconds when waiting.
        timeout: u64,
        /// Output format for status display.
        format: StatusFormat,
    },
    /// Inspect environment configuration details.
    EnvInspect {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
    },
    /// Check environment configuration for errors.
    EnvCheck {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Target shell type for compatibility checking.
        shell: crate::cli::ShellType,
    },
    /// List available environments in the project.
    EnvList {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Output format (e.g., "text", "json").
        format: String,
    },
    /// Execute one or more tasks with dependency resolution.
    Task {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Specific task name to run (None for interactive picker).
        name: Option<String>,
        /// Label filters to select tasks by labels.
        labels: Vec<String>,
        /// Optional environment name for task execution.
        environment: Option<String>,
        /// Output format (e.g., "text", "json").
        format: String,
        /// Whether to use the TUI for task execution.
        tui: bool,
        /// Whether to run in interactive mode.
        interactive: bool,
        /// Whether to show help for the task.
        help: bool,
        /// Whether to skip running task dependencies.
        skip_dependencies: bool,
        /// Continue running independent siblings after a task fails.
        continue_on_error: bool,
        /// Dry run mode: export DAG without executing.
        dry_run: DryRun,
        /// Only run tasks affected by changed files.
        affected: bool,
        /// Base git ref for affected-task comparison (implies --affected).
        from: Option<String>,
        /// Draw the task graph instead of running anything.
        graph: Option<crate::commands::task::GraphOptions>,
        /// Additional arguments to pass to the task.
        task_args: Vec<String>,
    },
    /// Execute an arbitrary command within the cuenv environment.
    Exec {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// The command to execute.
        command: String,
        /// Arguments to pass to the command.
        args: Vec<String>,
        /// Optional environment name to use.
        environment: Option<String>,
    },
    /// Format code based on formatters configuration.
    Fmt {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Check formatting (default) or apply formatting changes.
        mode: sync::FormatMode,
        /// Only run specific formatters.
        only: Option<Vec<String>>,
        /// Optional environment name whose `env` overlay formatters run with.
        environment: Option<String>,
    },
    /// Rewrite the 0.x project `env` as `vars` and pulls.
    MigrateEnv {
        /// Directory of the CUE module to migrate.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Whether to show the changes or write them.
        dry_run: cuenv_core::DryRun,
        /// A cuenv checkout whose schema checks the rewritten files.
        schema: Option<String>,
    },
    /// Initialize shell integration for the specified shell.
    ShellInit {
        /// Target shell type for initialization.
        shell: crate::cli::ShellType,
    },
    /// Create an independent hook session ID or inspect the supplied one.
    ShellSession {
        /// Show the current session instead of creating a new one.
        current: bool,
    },
    /// Refresh the current interactive shell environment.
    ShellRefresh,
    /// Allow a project's hooks to run.
    Allow {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Optional note explaining why the project is allowed.
        note: Option<String>,
        /// Skip confirmation prompt.
        yes: bool,
    },
    /// Deny a project's hooks from running.
    Deny {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
    },
    /// Export environment variables in shell format.
    Export {
        /// Target shell format (e.g., "bash", "zsh", "fish").
        shell: Option<String>,
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
    },
    /// Run CI pipeline generation or execution.
    Ci {
        /// CI command arguments.
        args: ci::CiArgs,
    },
    /// Add a new changeset entry.
    ChangesetAdd {
        /// Path to the repository root.
        path: String,
        /// Summary of the changes.
        summary: Option<String>,
        /// Detailed description of the changes.
        description: Option<String>,
        /// List of (package, bump type) pairs.
        packages: Vec<(String, String)>,
    },
    /// Show the status of pending changesets.
    ChangesetStatus {
        /// Path to the repository root.
        path: String,
        /// Output in JSON format.
        json: bool,
    },
    /// Generate changesets from commit history.
    ChangesetFromCommits {
        /// Path to the repository root.
        path: String,
        /// Git ref to start from.
        since: Option<String>,
    },
    /// Prepare a release by processing changesets.
    ReleasePrepare {
        /// Path to the repository root.
        path: String,
        /// Git ref to start from.
        since: Option<String>,
        /// Perform a dry run without making changes.
        dry_run: DryRun,
        /// Branch name for the release.
        branch: Option<String>,
        /// Version to release.
        version: Option<String>,
    },
    /// Update version numbers based on changesets.
    ReleaseVersion {
        /// Path to the repository root.
        path: String,
        /// Perform a dry run without making changes.
        dry_run: DryRun,
    },
    /// Publish packages to their registries.
    ReleasePublish {
        /// Path to the repository root.
        path: String,
        /// Perform a dry run without making changes.
        dry_run: DryRun,
    },
    /// Build and publish release binaries.
    ReleaseBinaries {
        /// Path to the repository root.
        path: String,
        /// Perform a dry run without making changes.
        dry_run: DryRun,
        /// Specific backends to use for building.
        backends: Option<Vec<String>>,
        /// Only build binaries, skip packaging and publishing.
        build_only: bool,
        /// Only package binaries, skip building and publishing.
        package_only: bool,
        /// Only publish binaries, skip building and packaging.
        publish_only: bool,
        /// Specific target platforms to build for.
        targets: Option<Vec<String>>,
        /// Version string override.
        version: Option<String>,
        /// Directory of prebuilt binaries to publish as they are.
        dist: Option<String>,
    },
    /// Check that release binaries link only to system libraries.
    ReleaseVerify {
        /// Binaries to check.
        files: Vec<String>,
    },
    /// Check that a commit is ready to be tagged as a release.
    ReleaseCheck {
        /// Path to the repository root.
        path: String,
        /// Version string override.
        version: Option<String>,
        /// Whether GitHub is queried for the commit's workflow runs.
        ci: crate::commands::release::CiCheck,
    },
    /// Publish the project's CUE module to the registry.
    ReleaseCue {
        /// Path to the repository root.
        path: String,
        /// Stop before anything is published.
        dry_run: DryRun,
        /// Version string override.
        version: Option<String>,
        /// The program that publishes the module.
        engine: cuenv_release::CueEngine,
        /// What a dry run reports about the module archive.
        listing: cuenv_release::FileListing,
    },
    /// Publish the Homebrew formula for uploaded release binaries.
    ReleaseHomebrew {
        /// Path to the repository root.
        path: String,
        /// Read the assets and build the formula without pushing it.
        dry_run: DryRun,
        /// Version string override.
        version: Option<String>,
    },
    /// Generate shell completion scripts.
    Completions {
        /// Target shell for completions.
        shell: Shell,
    },
    /// Synchronize generated files with their sources.
    Sync {
        /// Provider name (None = sync all providers)
        subcommand: Option<String>,
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Operation mode (write, dry-run, check).
        mode: sync::SyncMode,
        /// Scope (single path or entire workspace).
        scope: sync::SyncScope,
        /// Show diff for codegen (codegen-specific).
        show_diff: bool,
        /// CI provider filter.
        ci_provider: Option<String>,
        /// Tools to force re-resolution for (lock-specific).
        /// - `None`: use cached resolutions from lockfile
        /// - `Some(vec![])`: re-resolve ALL tools (`-u` with no args)
        /// - `Some(vec!["bun"])`: re-resolve only specified tools
        update_tools: Option<Vec<String>>,
    },
    /// Check that a secrets provider is ready for runtime secret resolution.
    SecretsSetup {
        /// The secrets provider to check.
        provider: crate::cli::SecretsProvider,
    },
    /// Activate OCI runtime binaries.
    RuntimeOciActivate,
    /// Download tools for current platform.
    ToolsDownload,
    /// Activate tools (output shell exports).
    ToolsActivate,
    /// List configured tools.
    ToolsList,
    /// Build container images defined in CUE configuration.
    Build {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Image names to build (empty = list all).
        names: Vec<String>,
        /// Label filters to select images by labels.
        labels: Vec<String>,
    },
    /// Bring up long-running services defined in CUE configuration.
    Up {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Specific service names to bring up (empty = all).
        services: Vec<String>,
        /// Label filters to select services by labels.
        labels: Vec<String>,
        /// Optional environment name to apply to service env vars.
        environment: Option<String>,
    },
    /// Request shutdown of the active service session.
    Down {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Service names to stop; empty stops the whole active session.
        services: Vec<String>,
    },
    /// View service logs.
    Logs {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Specific service names to view logs for (empty = all).
        services: Vec<String>,
        /// Stream appended persisted log lines until the active session exits.
        follow: bool,
        /// Number of lines to show before following.
        lines: usize,
    },
    /// List running services and their status.
    Ps {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Output format (table or json).
        output_format: String,
    },
    /// Restart one or more services.
    Restart {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Service names to restart.
        services: Vec<String>,
    },
    /// Plan, apply or inspect infrastructure managed through provider plugins.
    Infrastructure {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// What to do.
        action: infrastructure::InfrastructureAction,
        /// Complete named infrastructure configuration to select.
        environment: Option<String>,
        /// Whether a failed evaluation prints its CUE errors in full.
        diagnostics: infrastructure::CueDiagnostics,
    },
    /// Generate provider CUE types and pin providers in cuenv.lock.
    InfrastructureProvider {
        /// Directory inside the CUE module that receives the types.
        path: String,
        /// What to do.
        action: infrastructure::ProviderAction,
    },
    /// Show local and remote cache status.
    CacheStatus {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package name to evaluate.
        package: String,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Show local cache entry counts and disk usage.
    CacheStats {
        /// Path to the CUE module or project directory.
        path: String,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Verify integrity of the local cache, optionally repairing corrupt entries.
    CacheVerify {
        /// Path to the CUE module or project directory.
        path: String,
        /// Remove corrupt blobs and invalid/dangling action entries.
        repair: bool,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Garbage-collect aged or excess local cache entries and unreferenced blobs.
    CacheGc {
        /// Path to the CUE module or project directory.
        path: String,
        /// CUE package containing the cache configuration.
        package: String,
        /// Optional target maximum cache size string (e.g. `2G`).
        max_size: Option<String>,
        /// Optional maximum entry age string (e.g. `7d`).
        max_age: Option<String>,
        /// Preview deletions without removing files.
        dry_run: bool,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Remove unreferenced CAS blobs and stale temp directories.
    CachePrune {
        /// Path to the CUE module or project directory.
        path: String,
        /// Preview deletions without removing files.
        dry_run: bool,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Inspect a cached action's command, environment, platform, and input tree.
    CacheInspect {
        /// Action digest (`<sha256>` or `<sha256>/<size>`).
        digest: String,
        /// Path to the CUE module or project directory.
        path: String,
        /// Output format (`text` or `json`).
        format: String,
    },
    /// Diff two cached action digests to explain cache misses.
    CacheDiff {
        /// Baseline action digest (`<sha256>` or `<sha256>/<size>`).
        left: String,
        /// Target action digest (`<sha256>` or `<sha256>/<size>`).
        right: String,
        /// Path to the CUE module or project directory.
        path: String,
        /// Output format (`text` or `json`).
        format: String,
    },
}

impl Command {
    /// Print the CUE errors an infrastructure command withholds, when the
    /// command evaluates a project. Other commands are returned unchanged.
    #[must_use]
    pub fn with_cue_diagnostics(self, shown: infrastructure::CueDiagnostics) -> Self {
        match self {
            Self::Infrastructure {
                path,
                package,
                action,
                environment,
                ..
            } => Self::Infrastructure {
                path,
                package,
                action,
                environment,
                diagnostics: shown,
            },
            other => other,
        }
    }
}
