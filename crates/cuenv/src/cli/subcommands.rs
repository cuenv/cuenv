use super::OutputFormat;
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

/// Sync subcommands for generating different types of files.
#[derive(Subcommand, Debug, Clone)]
pub enum SyncCommands {
    /// Resolve OCI images and update lockfile.
    #[command(about = "Resolve OCI images and update lockfile")]
    Lock {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would be resolved without writing lockfile.
        #[arg(long, help = "Show what would be resolved without writing lockfile")]
        dry_run: bool,
        /// Check if lockfile is up-to-date.
        #[arg(long, help = "Check if lockfile is up-to-date")]
        check: bool,
        /// Sync lock for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync lock for all projects in the workspace"
        )]
        all: bool,
        /// Force re-resolution of tools, ignoring cached lockfile resolutions.
        /// Use without arguments to update all tools, or specify tool names.
        #[arg(
            long = "update",
            short = 'u',
            help = "Force re-resolution of tools. Use -u to update all, or -u bun jq to update specific tools.",
            num_args = 0..,
            value_name = "TOOLS",
            default_missing_value = ""
        )]
        update: Option<Vec<String>>,
    },
    /// Sync files from CUE codegen configurations in projects.
    #[command(about = "Sync files from CUE codegen configurations in projects")]
    Codegen {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would be generated without writing files.
        #[arg(long, help = "Show what would be generated without writing files")]
        dry_run: bool,
        /// Check if files are in sync without making changes.
        #[arg(long, help = "Check if files are in sync without making changes")]
        check: bool,
        /// Show diff for files that would change.
        #[arg(long, help = "Show diff for files that would change")]
        diff: bool,
        /// Sync codegen for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync codegen for all projects in the workspace"
        )]
        all: bool,
    },
    /// Sync CI workflow files from CUE configuration.
    #[command(about = "Sync CI workflow files from CUE configuration")]
    Ci {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would be generated without writing files.
        #[arg(long, help = "Show what would be generated without writing files")]
        dry_run: bool,
        /// Check if CI workflows are in sync without making changes.
        #[arg(
            long,
            help = "Check if CI workflows are in sync without making changes"
        )]
        check: bool,
        /// Sync CI workflows for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync CI workflows for all projects in the workspace"
        )]
        all: bool,
        /// Filter to specific provider (github, buildkite).
        #[arg(long, help = "Filter to specific provider (github, buildkite)")]
        provider: Option<String>,
    },
    /// Sync VCS dependencies from CUE configuration.
    #[command(about = "Sync VCS dependencies from CUE configuration")]
    Vcs {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would be synced without writing files.
        #[arg(long, help = "Show what would be synced without writing files")]
        dry_run: bool,
        /// Check if VCS dependencies are in sync without making changes.
        #[arg(
            long,
            help = "Check if VCS dependencies are in sync without making changes"
        )]
        check: bool,
        /// Sync VCS dependencies for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync VCS dependencies for all projects in the workspace"
        )]
        all: bool,
        /// Force re-resolution of VCS refs. Use without arguments to update all, or specify names.
        #[arg(
            long = "update",
            short = 'u',
            help = "Force re-resolution of VCS refs. Use -u to update all, or -u mylib to update specific dependencies.",
            num_args = 0..,
            value_name = "NAMES",
            default_missing_value = ""
        )]
        update: Option<Vec<String>>,
    },
    /// Sync ignore files, editor config and CODEOWNERS from .rules.cue files.
    #[command(about = "Sync ignore files, editor config and CODEOWNERS from .rules.cue files")]
    Rules {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would change without writing files.
        #[arg(long, help = "Show what would change without writing files")]
        dry_run: bool,
        /// Check if rules outputs are in sync without making changes.
        #[arg(
            long,
            help = "Check if rules outputs are in sync without making changes"
        )]
        check: bool,
        /// Sync rules outputs for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync rules outputs for all projects in the workspace"
        )]
        all: bool,
    },
    /// Sync the pre-push git hook from project configuration.
    #[command(about = "Sync the pre-push git hook from project configuration")]
    GitHooks {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would change without writing files.
        #[arg(long, help = "Show what would change without writing files")]
        dry_run: bool,
        /// Check if git hooks are in sync without making changes.
        #[arg(long, help = "Check if git hooks are in sync without making changes")]
        check: bool,
        /// Sync git hooks for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync git hooks for all projects in the workspace"
        )]
        all: bool,
    },
    /// Write scripts.gen.cue from each project's scriptDirs.
    #[command(about = "Write scripts.gen.cue from each project's scriptDirs")]
    Scripts {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Show what would change without writing files.
        #[arg(long, help = "Show what would change without writing files")]
        dry_run: bool,
        /// Check the .gitignore section of scripts.gen.cue and script name clashes, writing nothing.
        #[arg(
            long,
            help = "Check the .gitignore section of scripts.gen.cue and script name clashes, writing nothing"
        )]
        check: bool,
        /// Sync scripts for all projects in the workspace.
        #[arg(
            long = "all",
            short = 'A',
            help = "Sync scripts for all projects in the workspace"
        )]
        all: bool,
    },
    /// Regenerate infrastructure provider CUE types from cuenv.lock.
    #[command(about = "Regenerate infrastructure provider CUE types from cuenv.lock")]
    Infrastructure {
        /// Directory inside the CUE module whose cuenv.lock to read.
        #[arg(
            long,
            short = 'p',
            help = "Directory inside the CUE module whose cuenv.lock to read",
            default_value = "."
        )]
        path: String,
        /// Show what would change without writing files.
        #[arg(long, help = "Show what would change without writing files")]
        dry_run: bool,
        /// Fail when generated types are missing or differ.
        #[arg(long, help = "Fail when generated types are missing or differ")]
        check: bool,
    },
}

/// Secrets subcommands for managing secret providers.
#[derive(Subcommand, Debug, Clone)]
pub enum SecretsCommands {
    /// Check that a secret provider is ready to use.
    #[command(about = "Check that a secret provider is ready to use")]
    Setup {
        /// Provider to set up.
        #[arg(help = "Provider to set up", value_enum)]
        provider: SecretsProvider,
    },
}

/// Infrastructure subcommands (Terraform provider plugins + Turso or D1 state).
#[derive(Subcommand, Debug, Clone)]
pub enum InfrastructureCommands {
    /// Install pinned providers and regenerate their CUE types.
    #[command(about = "Install pinned providers and regenerate their CUE types")]
    Init {
        /// Path inside the CUE module containing cuenv.lock.
        #[arg(long, short = 'p', default_value = ".")]
        path: String,
    },
    /// Show the changes `apply` would make.
    #[command(about = "Show the changes `apply` would make")]
    Plan {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
    },
    /// Create, update, replace and delete resources to match the configuration.
    #[command(about = "Converge managed resources on the configuration")]
    Apply {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Apply without an interactive confirmation.
        #[arg(
            long,
            short = 'y',
            alias = "auto-approve",
            help = "Apply without an interactive confirmation"
        )]
        yes: bool,
        /// Create resources of the selected environment even though the same
        /// addresses are recorded for the project without `--env`.
        #[arg(
            long,
            help = "With --env: create resources whose addresses are also recorded without --env, as separate objects"
        )]
        allow_separate_state: bool,
        /// Start state for this identity although state written from this
        /// directory exists under an identity the configuration no longer
        /// declares (a probable rename).
        #[arg(
            long,
            help = "Start state for this identity even though state written from this directory exists under an undeclared identity (a probable rename)"
        )]
        new_identity: bool,
        /// Apply only if the plan made under the lock has this reviewed plan
        /// digest, as `plan` printed it.
        #[arg(
            long,
            value_name = "DIGEST",
            help = "Apply only if the plan made under the lock has this reviewed plan digest (`sha256:…`, as `plan` prints it)"
        )]
        expect_plan: Option<String>,
    },
    /// Record an existing provider resource in managed state.
    #[command(about = "Import an existing provider resource into managed state")]
    Import {
        /// Configured resource address, such as `cloudflare_zone.primary`.
        #[arg(help = "Configured resource address, such as cloudflare_zone.primary")]
        address: String,
        /// Opaque identifier accepted by the provider's import implementation.
        #[arg(help = "Provider-specific identifier of the existing resource")]
        identifier: String,
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Start state for this identity although state written from this
        /// directory exists under an identity the configuration no longer
        /// declares (a probable rename).
        #[arg(
            long,
            help = "Start state for this identity even though state written from this directory exists under an undeclared identity (a probable rename)"
        )]
        new_identity: bool,
    },
    /// Delete every managed resource the project owns.
    #[command(about = "Delete every managed resource the project owns")]
    Destroy {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Destroy without an interactive confirmation.
        #[arg(
            long,
            short = 'y',
            alias = "auto-approve",
            help = "Destroy without an interactive confirmation"
        )]
        yes: bool,
        /// Start state for this identity although state written from this
        /// directory exists under an identity the configuration no longer
        /// declares (a probable rename).
        #[arg(
            long,
            help = "Start state for this identity even though state written from this directory exists under an undeclared identity (a probable rename)"
        )]
        new_identity: bool,
    },
    /// Inspect and repair recorded state (`list` when no subcommand is given).
    #[command(about = "Inspect and repair recorded state (`list` when no subcommand is given)")]
    State {
        /// State subcommand; `list` when omitted.
        #[command(subcommand)]
        subcommand: Option<InfrastructureStateCommands>,
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = ".",
            global = true
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv",
            global = true
        )]
        package: String,
    },
    /// Generate typed CUE for providers and pin them in cuenv.lock.
    #[command(about = "Generate typed CUE for providers and pin them in cuenv.lock")]
    Provider {
        /// Provider subcommand.
        #[command(subcommand)]
        subcommand: InfrastructureProviderCommands,
        /// Directory inside the CUE module that receives the types.
        #[arg(
            long,
            short = 'p',
            help = "Directory inside the CUE module that receives the types",
            default_value = ".",
            global = true
        )]
        path: String,
    },
    /// Show the project's state lock, or release it by identifier.
    #[command(about = "Show the project's state lock, or release it by identifier")]
    Unlock {
        /// Identifier of the lock to release; omit it to see who holds the lock.
        #[arg(help = "Identifier of the lock to release; omit it to see who holds the lock")]
        lock_identifier: Option<String>,
        /// Act on the lock of the project with this CUE module path instead of
        /// the evaluated project's (see `state locks`).
        #[arg(
            long,
            help = "CUE module path of the project whose lock to show or release, instead of the evaluated project's"
        )]
        module: Option<String>,
        /// Act on the lock of the project with this name instead of the
        /// evaluated project's (see `state locks`).
        #[arg(
            long,
            help = "Name of the project whose lock to show or release, instead of the evaluated project's"
        )]
        project: Option<String>,
        /// Release a lock `state migrate` left on migrated SQL state.
        #[arg(
            long,
            help = "Allow releasing a migration fence (a `migrated-` lock that keeps writes off migrated SQL state)"
        )]
        migration_fence: bool,
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
    },
}

/// `cuenv infrastructure provider` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum InfrastructureProviderCommands {
    /// Generate CUE types for a provider release and pin it in cuenv.lock.
    #[command(
        about = "Generate CUE types for a provider release and pin it in cuenv.lock",
        long_about = "Install a provider release, generate CUE types from its schema into the CUE \
                      module's cue.mod/gen, and pin its version, schema digest and archive \
                      checksums in cuenv.lock. Prints the imports and the `providers` entry to \
                      use. Your CUE files are not changed."
    )]
    Add {
        /// Provider source and exact version, such as `hashicorp/random@3.9.1`.
        #[arg(help = "Provider source and exact version, such as hashicorp/random@3.9.1")]
        release: String,
    },
    /// Delete a provider's generated CUE types and its cuenv.lock pin.
    #[command(about = "Delete a provider's generated CUE types and its cuenv.lock pin")]
    Remove {
        /// Provider source address, such as `hashicorp/random`.
        #[arg(help = "Provider source address, such as hashicorp/random")]
        source: String,
    },
}

/// `cuenv infrastructure state` subcommands.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum InfrastructureStateCommands {
    /// List managed resources recorded in state (the default).
    #[command(about = "List managed resources recorded in state (the default)")]
    List,
    /// List the locks held in the state backend for this CUE module.
    #[command(about = "List the locks held in the state backend for this CUE module")]
    Locks {
        /// List every lock the backend holds, with the options that release
        /// each one.
        #[arg(
            long,
            help = "List every lock the state backend holds, not only this module's"
        )]
        all: bool,
    },
    /// Print the project's recorded state as JSON.
    #[command(
        about = "Print the project's recorded state as JSON",
        long_about = "Print the project's recorded state as JSON: every record, the lock and the \
                      last writer. The output contains provider secrets in plaintext."
    )]
    Pull,
    /// Write an earlier version of the project's state back (S3 state).
    #[command(about = "Write an earlier version of the project's state back (S3 state)")]
    Restore {
        /// Serial of the history snapshot to restore; the newest by default.
        #[arg(
            long,
            help = "Serial of the history snapshot to restore; the newest by default"
        )]
        serial: Option<u64>,
        /// Restore without an interactive confirmation.
        #[arg(
            long,
            short = 'y',
            help = "Restore without an interactive confirmation"
        )]
        yes: bool,
    },
    /// Copy the project's state to the `migrateStateTo` backend.
    #[command(
        about = "Copy the project's state to the backend named by `infrastructure.migrateStateTo`"
    )]
    Migrate {
        /// Confirm that all clients of both stores are stopped for migration.
        #[arg(
            long,
            help = "Confirm that all clients, restores, unlocks and in-flight operations on both stores are stopped through configuration cutover"
        )]
        confirm_maintenance: bool,
        /// Stable identity of the physical source bucket or database.
        #[arg(
            long,
            help = "Stable UUID identifying the physical source bucket or database"
        )]
        source_physical_identity: Option<uuid::Uuid>,
        /// Stable identity of the physical target bucket.
        #[arg(long, help = "Stable UUID identifying the physical target bucket")]
        target_physical_identity: Option<uuid::Uuid>,
        /// Migrate every environment the source holds state for.
        #[arg(
            long,
            help = "Migrate every environment the source holds state for, declared or not"
        )]
        all: bool,
        /// Upgrade an older SQL source to the current schema first.
        #[arg(
            long,
            help = "Upgrade an older SQL source to the current schema first (projects pinned to older cuenv on that database stop working)"
        )]
        upgrade_source: bool,
        /// Undo a migration: release the source fence and retire the copy.
        #[arg(
            long,
            help = "Undo a migration: release the source fence and retire the target copy"
        )]
        rollback: bool,
        /// With --rollback: copy changes made to the target back to the
        /// source first.
        #[arg(
            long,
            requires = "rollback",
            help = "With --rollback: copy changes made in the target back to the source first"
        )]
        copy_back: bool,
    },
    /// Move state recorded under another identity to this project (S3 state).
    #[command(
        about = "Move state recorded under another project name, package or environment to this project (S3 state)"
    )]
    Rename {
        /// Project name the state is recorded under.
        #[arg(long, help = "Project name the state is recorded under")]
        from_project: Option<String>,
        /// CUE package the state is recorded under.
        #[arg(long, help = "CUE package the state is recorded under")]
        from_package: Option<String>,
        /// Environment the state is recorded under; the selected one by
        /// default.
        #[arg(
            long,
            conflicts_with = "from_no_env",
            help = "Environment the state is recorded under; the selected one by default"
        )]
        from_env: Option<String>,
        /// The state is recorded for the identity without --env.
        #[arg(long, help = "The state is recorded for the identity without --env")]
        from_no_env: bool,
    },
    /// Forget one managed resource without touching the real object.
    #[command(about = "Forget one managed resource without touching the real object")]
    Remove {
        /// Address of the resource, such as `random_pet.pet`.
        #[arg(help = "Address of the resource, such as `random_pet.pet`")]
        address: String,
    },
    /// Record changes an earlier run could not record and saved locally.
    #[command(about = "Record changes an earlier run could not record and saved locally")]
    Recover {
        /// Write a saved record even when the stored record changed since it
        /// was saved, overwriting the newer record.
        #[arg(
            long,
            help = "Write a saved record even when the stored record changed since it was saved, overwriting the newer record"
        )]
        force: bool,
        /// Accept a saved record that was saved for a different state backend
        /// (or without a backend binding) than the one in use.
        #[arg(
            long,
            help = "Accept a saved record that was saved for a different state backend than the one in use"
        )]
        accept_backend: bool,
    },
    /// Deprecated: does nothing.
    #[command(
        about = "Deprecated: does nothing; a project's state follows it wherever its directory moves"
    )]
    Adopt,
}

impl InfrastructureCommands {
    /// CUE package the subcommand evaluates.
    #[must_use]
    pub fn package(&self) -> &str {
        match self {
            Self::Plan { package, .. }
            | Self::Apply { package, .. }
            | Self::Import { package, .. }
            | Self::Destroy { package, .. }
            | Self::State { package, .. }
            | Self::Unlock { package, .. } => package,
            // Provider types are generated without evaluating CUE.
            Self::Init { .. } | Self::Provider { .. } => "cuenv",
        }
    }
}

/// The program that publishes the CUE module.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueEngineArg {
    /// rscue, in process.
    Rscue,
    /// The `cue` binary.
    Cue,
}

/// Supported secret providers that require setup.
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum SecretsProvider {
    /// 1Password (checks that the `op` CLI is installed and authenticated).
    Onepassword,
    /// Infisical (checks REST API authentication environment).
    Infisical,
}

/// Runtime subcommands for managing runtime environments.
#[derive(Subcommand, Debug, Clone)]
pub enum RuntimeCommands {
    /// OCI runtime management.
    #[command(about = "OCI runtime management")]
    Oci {
        /// OCI subcommand to execute.
        #[command(subcommand)]
        subcommand: OciCommands,
    },
}

/// OCI runtime subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum OciCommands {
    /// Activate OCI binaries for the current environment.
    #[command(about = "Activate OCI binaries for the current environment")]
    Activate,
}

/// Tools subcommands for multi-source tool management.
#[derive(Subcommand, Debug, Clone)]
pub enum ToolsCommands {
    /// Download tools for the current platform.
    #[command(about = "Download tools for the current platform from lockfile")]
    Download,
    /// Activate tools (output inferred shell exports from lockfile tool metadata).
    #[command(about = "Activate tools (output inferred shell exports from lockfile tool metadata)")]
    Activate,
    /// List configured tools.
    #[command(about = "List configured tools from lockfile")]
    List,
}

/// Output format for status command.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, ValueEnum, Serialize, Deserialize, Default)]
#[must_use]
pub enum StatusFormat {
    /// Default detailed text format.
    #[default]
    Text,
    /// Short format (e.g., "[3/5]").
    Short,
    /// Starship module format (JSON).
    Starship,
}

impl std::fmt::Display for StatusFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Text => "text",
            Self::Short => "short",
            Self::Starship => "starship",
        };
        write!(f, "{s}")
    }
}

/// Environment variable subcommands.
#[derive(Subcommand, Debug)]
pub enum EnvCommands {
    /// Inspect or recover abandoned hook runs after the operator drains them.
    #[command(about = "Inspect or recover abandoned hook runs")]
    Recover {
        /// List durable reservations, including runs whose project directory no longer exists.
        #[arg(long, conflicts_with_all = ["directory_key", "instance_hash", "run_id", "drained"])]
        list: bool,
        /// Directory identity printed by `recover --list`.
        #[arg(long, required_unless_present = "list")]
        directory_key: Option<String>,
        /// Instance identity printed by `recover --list`.
        #[arg(long, required_unless_present = "list")]
        instance_hash: Option<String>,
        /// Exact run UUID printed by `recover --list`.
        #[arg(long, required_unless_present = "list")]
        run_id: Option<String>,
        /// Attest that the run and any descendants have been stopped externally.
        #[arg(long, required_unless_present = "list")]
        drained: bool,
    },
    /// List the declared variables, or print what one consumer receives.
    #[command(about = "List the declared variables, or print what one consumer receives")]
    Print {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Output format for environment variables.
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Env
        )]
        output_format: OutputFormat,
        /// Print what this task receives.
        #[arg(
            long,
            value_name = "TASK",
            conflicts_with_all = ["exec", "shell"],
            help = "Print the variables this task receives"
        )]
        task: Option<String>,
        /// Print what this `cuenv exec` command receives.
        #[arg(
            long,
            value_name = "COMMAND",
            conflicts_with_all = ["task", "shell"],
            help = "Print the variables `cuenv exec COMMAND` receives"
        )]
        exec: Option<String>,
        /// Print what the shell receives.
        #[arg(
            long,
            conflicts_with_all = ["task", "exec"],
            help = "Print the variables the shell receives"
        )]
        shell: bool,
    },
    /// Load environment and execute hooks in background.
    #[command(about = "Load environment and execute hooks in background")]
    Load {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
    },
    /// Show hook execution status.
    #[command(about = "Show hook execution status")]
    Status {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Wait for hooks to complete before returning.
        #[arg(long, help = "Wait for hooks to complete before returning")]
        wait: bool,
        /// Timeout in seconds for waiting.
        #[arg(long, help = "Timeout in seconds for waiting", default_value = "300")]
        timeout: u64,
        /// Output format for status information.
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = StatusFormat::Text
        )]
        output_format: StatusFormat,
    },
    /// Inspect cached hook state for the current config.
    #[command(about = "Inspect cached hook state for the current config")]
    Inspect {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
    },
    /// Check hook status and output environment for shell.
    #[command(about = "Check hook status and output environment for shell")]
    Check {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Shell type for export format.
        #[arg(
            long,
            help = "Shell type for export format",
            value_enum,
            default_value_t = ShellType::Bash
        )]
        shell: ShellType,
    },
    /// List available environments.
    #[command(about = "List available environments")]
    List {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Output format for the environment list.
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
}

/// Shell integration subcommands.
#[derive(Subcommand, Debug)]
pub enum ShellCommands {
    /// Generate shell integration script.
    #[command(about = "Generate shell integration script")]
    Init {
        /// Shell type to generate integration for.
        #[arg(help = "Shell type", value_enum)]
        shell: ShellType,
    },
    /// Create an independent hook execution session, or show the current one.
    #[command(about = "Generate a fresh hook execution session ID")]
    Session {
        /// Show the session supplied by the current shell integration.
        #[arg(long)]
        current: bool,
    },
    /// Refresh and apply the environment in the initialized shell.
    Refresh,
}

/// Supported shell types for integration.
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum ShellType {
    /// Fish shell.
    Fish,
    /// Bash shell.
    Bash,
    /// Zsh shell.
    Zsh,
}

/// Changeset management subcommands.
#[derive(Subcommand, Debug)]
pub enum ChangesetCommands {
    /// Add a new changeset (interactive if no args provided).
    #[command(about = "Add a new changeset (interactive if no args provided)")]
    Add {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Summary of the change (interactive if omitted).
        #[arg(
            long,
            short = 's',
            help = "Summary of the change (interactive if omitted)"
        )]
        summary: Option<String>,
        /// Detailed description of the change.
        #[arg(long, short = 'd', help = "Detailed description of the change")]
        description: Option<String>,
        /// Package and bump type (format: package:bump).
        #[arg(
            long,
            short = 'P',
            help = "Package and bump type (format: package:bump, e.g., my-pkg:minor). Interactive if omitted.",
            value_name = "PACKAGE:BUMP"
        )]
        packages: Vec<String>,
    },
    /// Show pending changesets.
    #[command(about = "Show pending changesets")]
    Status {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Output in JSON format for CI consumption.
        #[arg(long, help = "Output in JSON format for CI consumption")]
        json: bool,
    },
    /// Generate changeset from conventional commits.
    #[command(about = "Generate changeset from conventional commits")]
    FromCommits {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Tag to start from (default: latest).
        #[arg(long, short = 's', help = "Tag to start from (default: latest)")]
        since: Option<String>,
    },
}

/// Release management subcommands.
#[derive(Subcommand, Debug)]
pub enum ReleaseCommands {
    /// Prepare a release: analyze commits, bump versions, generate changelog, commit to a branch.
    #[command(
        about = "Prepare a release: analyze commits, bump versions, generate changelog, commit to a branch"
    )]
    Prepare {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Git tag or ref to analyze commits from.
        #[arg(long, short = 's', help = "Git tag or ref to analyze commits from")]
        since: Option<String>,
        /// Preview changes without applying.
        #[arg(long, help = "Preview changes without applying")]
        dry_run: bool,
        /// Branch name for the release.
        #[arg(
            long,
            help = "Branch name for the release (default: release/<version> for fixed versioning, else release/next)"
        )]
        branch: Option<String>,
        /// Version to release, for projects with `packages.strategy: "fixed"`.
        #[arg(
            long,
            help = "Version to release; default: bumped from the conventional commits since the last tag"
        )]
        version: Option<String>,
        /// Deprecated and ignored: `prepare` never opens a pull request.
        /// Accepted so that scripts written for earlier releases still run.
        #[arg(long, hide = true)]
        no_pr: bool,
    },
    /// Calculate and apply version bumps from changesets.
    #[command(about = "Calculate and apply version bumps from changesets")]
    Version {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Show what would change without making changes.
        #[arg(long, help = "Show what would change without making changes")]
        dry_run: bool,
    },
    /// Publish workspace packages to crates.io in dependency order.
    #[command(about = "Publish workspace packages to crates.io in dependency order")]
    Publish {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Show what would be published without publishing.
        #[arg(long, help = "Show what would be published without publishing")]
        dry_run: bool,
    },
    /// Build, package, and publish binary releases to configured backends.
    #[command(about = "Build, package, and publish binary releases to configured backends")]
    Binaries {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Preview without making changes.
        #[arg(long, help = "Preview without making changes")]
        dry_run: bool,
        /// Only run specific backend(s).
        #[arg(long, help = "Only run specific backend(s)", value_delimiter = ',')]
        backend: Option<Vec<String>>,
        /// Build only, don't publish.
        #[arg(long, help = "Build only, don't publish")]
        build_only: bool,
        /// Package only, don't publish (assumes binaries exist).
        #[arg(long, help = "Package only, don't publish (assumes binaries exist)")]
        package_only: bool,
        /// Publish only (requires existing artifacts).
        #[arg(long, help = "Publish only (requires existing artifacts)")]
        publish_only: bool,
        /// Target platform(s) to build.
        #[arg(long, help = "Target platform(s) to build", value_delimiter = ',')]
        target: Option<Vec<String>>,
        /// Version to release (default: from Cargo.toml).
        #[arg(long, help = "Version to release (default: from Cargo.toml)")]
        version: Option<String>,
        /// Directory of prebuilt binaries to publish as they are.
        #[arg(
            long,
            help = "Directory of prebuilt binaries (<dir>/<target>/<binary>); default dist when release.backends.github.assets is \"binary\""
        )]
        dist: Option<String>,
    },
    /// Check that release binaries link only to system libraries.
    #[command(
        about = "Check that release binaries link only to system libraries",
        long_about = "Reads the ELF or Mach-O headers of each file and refuses a binary that \
                      only runs on the machine that built it: an interpreter, RPATH, RUNPATH \
                      or library outside the system, such as anything under /nix/store. \
                      Exits non-zero when any file fails."
    )]
    Verify {
        /// Binaries to check.
        #[arg(required = true, help = "Binaries to check")]
        files: Vec<String>,
    },
    /// Check that a commit is ready to be tagged as a release.
    #[command(
        about = "Check that a commit is ready to be tagged as a release",
        long_about = "Reads the repository and GitHub without changing anything: HEAD is the \
                      tip of the default branch, the version agrees across Cargo.toml and \
                      every Cargo.lock, release notes exist, the tag is free, and every \
                      workflow in release.requiredWorkflows passed on the commit. Exits \
                      non-zero when anything fails."
    )]
    Check {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Version to check (default: from Cargo.toml).
        #[arg(long, help = "Version to check (default: from Cargo.toml)")]
        version: Option<String>,
        /// Skip the GitHub workflow check.
        #[arg(long, help = "Skip the GitHub workflow check (works offline)")]
        offline: bool,
    },
    /// Publish the project's CUE module to the CUE registry.
    #[command(
        about = "Publish the project's CUE module to the CUE registry",
        long_about = "Builds the module archive from the checked-out commit and pushes it to \
                      the registry in process, with the credentials cuenv finds (`cue login`, \
                      the Docker config, or CUE_REGISTRY). `--engine cue` runs `cue mod publish` \
                      on a recreation of the commit instead. Configured by release.backends.cue."
    )]
    Cue {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Build the archive and manifest, but publish nothing.
        #[arg(long, help = "Build the archive and manifest, but publish nothing")]
        dry_run: bool,
        /// Version to release (default: from Cargo.toml).
        #[arg(long, help = "Version to release (default: from Cargo.toml)")]
        version: Option<String>,
        /// The program that publishes the module.
        #[arg(
            long,
            value_enum,
            default_value = "rscue",
            env = "CUENV_RELEASE_CUE_ENGINE",
            help = "The program that publishes the module: rscue (in process) or the cue binary"
        )]
        engine: CueEngineArg,
        /// With --dry-run, list the files of the module archive.
        #[arg(long, help = "With --dry-run, list the files of the module archive")]
        files: bool,
    },
    /// Publish the Homebrew formula for a release whose binaries are uploaded.
    #[command(
        about = "Publish the Homebrew formula for a release whose binaries are uploaded",
        long_about = "Downloads <binary>-<target> of each target from the GitHub release, \
                      checksums them, and pushes the formula to the tap configured in \
                      release.backends.homebrew. Run it after the binaries are uploaded."
    )]
    Homebrew {
        /// Path to project root.
        #[arg(long, short = 'p', help = "Path to project root", default_value = ".")]
        path: String,
        /// Read the assets and print the formula without pushing it.
        #[arg(
            long,
            help = "Read the assets and print the formula without pushing it"
        )]
        dry_run: bool,
        /// Version to release (default: from Cargo.toml).
        #[arg(long, help = "Version to release (default: from Cargo.toml)")]
        version: Option<String>,
    },
}

/// Cache diagnostics and maintenance subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum CacheCommands {
    /// Show local cache location and remote cache connectivity status.
    #[command(about = "Show local cache location and remote cache connectivity status")]
    Status {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Show local CAS and ActionCache entry counts and disk usage.
    #[command(about = "Show local CAS and ActionCache entry counts and disk usage")]
    Stats {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Verify digest and referential integrity of the local cache.
    #[command(about = "Verify digest and referential integrity of the local cache")]
    Verify {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Remove corrupt blobs and invalid or dangling action entries.
        #[arg(
            long,
            help = "Remove corrupt CAS blobs and invalid/dangling ActionCache entries"
        )]
        repair: bool,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Garbage-collect aged or excess local cache entries and unreferenced blobs.
    #[command(about = "Garbage-collect aged or excess local cache entries and unreferenced blobs")]
    Gc {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// CUE package containing the cache configuration.
        #[arg(long, default_value = "cuenv")]
        package: String,
        /// Target upper bound on local cache size (e.g. 500M, 2G, 10GiB).
        #[arg(
            long,
            help = "Target upper bound on local cache size (e.g. 500M, 2G, 10GiB)"
        )]
        max_size: Option<String>,
        /// Evict action entries older than this duration (e.g. 7d, 24h, 30m).
        #[arg(
            long,
            help = "Evict action entries older than this duration (e.g. 7d, 24h, 30m)"
        )]
        max_age: Option<String>,
        /// Show what would be removed without deleting any files.
        #[arg(long, help = "Show what would be removed without deleting any files")]
        dry_run: bool,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Remove unreferenced CAS blobs and stale temp directories.
    #[command(about = "Remove unreferenced CAS blobs and stale temp directories")]
    Prune {
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Show what would be removed without deleting any files.
        #[arg(long, help = "Show what would be removed without deleting any files")]
        dry_run: bool,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Inspect a cached action's command, environment, platform, and input tree.
    #[command(about = "Inspect a cached action's command, environment, platform, and input tree")]
    Inspect {
        /// Action digest (`<sha256>` or `<sha256>/<size>`).
        #[arg(help = "Action digest (<sha256> or <sha256>/<size>)")]
        digest: String,
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
    /// Diff two cached action digests to explain why they produced different keys.
    #[command(about = "Diff two cached action digests to explain why they produced different keys")]
    Diff {
        /// Baseline action digest (`<sha256>` or `<sha256>/<size>`).
        #[arg(help = "Baseline action digest (<sha256> or <sha256>/<size>)")]
        left: String,
        /// Target action digest (`<sha256>` or `<sha256>/<size>`).
        #[arg(help = "Target action digest (<sha256> or <sha256>/<size>)")]
        right: String,
        /// Path to directory containing CUE files.
        #[arg(
            long,
            short = 'p',
            help = "Path to directory containing CUE files",
            default_value = "."
        )]
        path: String,
        /// Output format (text or json).
        #[arg(
            long = "output",
            short = 'o',
            help = "Output format",
            value_enum,
            default_value_t = OutputFormat::Text
        )]
        output_format: OutputFormat,
    },
}

/// Subcommands that rewrite 0.x configuration for the current schema.
#[derive(Subcommand, Debug)]
pub enum MigrateCommands {
    /// Rewrite the project `env` as `vars` and the pulls that keep delivering it.
    #[command(
        about = "Rewrite the 0.x project `env` as `vars`, and write the pulls that keep each consumer receiving what it did",
        long_about = "Rewrite the 0.x project `env` as `vars` and `schema.#Scoped` values, and write, \
for every task, service, `exec` command, shell and the infrastructure engine, the pulls that \
keep delivering what the old `env` delivered. Shows the changes unless --write is given. A \
file that cannot be rewritten safely is left alone and reported with its line."
    )]
    Env {
        /// Directory of the CUE module to migrate: the project there and every project below it.
        #[arg(
            long,
            short = 'p',
            help = "Directory to migrate: the project there and every project below it",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Write the changes instead of showing them.
        #[arg(long, help = "Write the changes instead of only showing them")]
        write: bool,
        /// A cuenv checkout whose `schema` and `contrib` the rewritten copy is checked with.
        #[arg(
            long,
            help = "Directory of a cuenv checkout (or release) whose schema checks the rewritten files; needed when the module still depends on a schema without `vars`"
        )]
        schema: Option<String>,
    },
}

impl MigrateCommands {
    /// CUE package the subcommand evaluates.
    #[must_use]
    pub fn package(&self) -> &str {
        match self {
            Self::Env { package, .. } => package,
        }
    }
}

/// What `cuenv query` lists. The output is always JSON.
#[derive(Subcommand, Debug, Clone)]
pub enum QueryCommands {
    /// List the projects of the module.
    #[command(about = "List the projects of the module as JSON")]
    Projects {
        /// Path to a directory inside the module.
        #[arg(
            long,
            short = 'p',
            help = "Path to a directory inside the module",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Keep projects whose name matches this glob.
        #[arg(long, help = "Keep projects whose name matches this glob")]
        name: Option<String>,
        /// Keep projects with a task the changed files affect.
        #[arg(long, help = "Keep projects with a task the changed files affect")]
        affected: bool,
        /// Compare against this git ref (merge base with HEAD) instead of HEAD.
        #[arg(
            long,
            requires = "affected",
            help = "Compare against this git ref instead of uncommitted changes"
        )]
        from: Option<String>,
    },
    /// List the tasks of the module's projects.
    #[command(about = "List the tasks of the module's projects as JSON")]
    Tasks {
        /// Path to a directory inside the module.
        #[arg(
            long,
            short = 'p',
            help = "Path to a directory inside the module",
            default_value = "."
        )]
        path: String,
        /// Name of the CUE package to evaluate.
        #[arg(
            long,
            help = "Name of the CUE package to evaluate",
            default_value = "cuenv"
        )]
        package: String,
        /// Keep tasks of projects whose name matches this glob.
        #[arg(long, help = "Keep tasks of projects whose name matches this glob")]
        project: Option<String>,
        /// Keep tasks with this label; repeat to require several.
        #[arg(
            long = "label",
            help = "Keep tasks with this label; repeat to require several"
        )]
        labels: Vec<String>,
        /// Keep tasks whose name matches this glob.
        #[arg(long, help = "Keep tasks whose name matches this glob")]
        name: Option<String>,
        /// Keep tasks the changed files affect.
        #[arg(long, help = "Keep tasks the changed files affect")]
        affected: bool,
        /// Compare against this git ref (merge base with HEAD) instead of HEAD.
        #[arg(
            long,
            requires = "affected",
            help = "Compare against this git ref instead of uncommitted changes"
        )]
        from: Option<String>,
    },
}
