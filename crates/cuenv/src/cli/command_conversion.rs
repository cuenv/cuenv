use super::{
    CacheCommands, ChangesetCommands, Commands, EnvCommands, InfrastructureCommands,
    MigrateCommands, OciCommands, QueryCommands, ReleaseCommands, RuntimeCommands, SecretsCommands,
    ShellCommands, SyncCommands, ToolsCommands,
};
use crate::commands::Command;
use crate::commands::env::PrintConsumer;
use crate::commands::query::{AffectedBase, ProjectFilter, QueryRequest, QueryTarget, TaskFilter};
use crate::commands::sync::{FormatMode, SyncMode, SyncScope};
use crate::commands::task::{AffectedMarks, GraphDirection, GraphOptions};

impl Commands {
    /// Convert CLI commands to internal Command representation.
    ///
    /// The environment parameter comes from the global CLI flag.
    #[must_use]
    pub fn into_command(self, environment: Option<String>) -> Command {
        match self {
            command @ (Self::Version { .. }
            | Self::Info { .. }
            | Self::Audit { .. }
            | Self::Exec { .. }
            | Self::Fmt { .. }
            | Self::Allow { .. }
            | Self::Deny { .. }
            | Self::Export { .. }
            | Self::Ci(_)
            | Self::Completions { .. }) => command.into_general_command(environment),
            command @ Self::Task { .. } => command.into_task_command(environment),
            command @ (Self::Env { .. }
            | Self::Shell { .. }
            | Self::Changeset { .. }
            | Self::Release { .. }
            | Self::Migrate { .. }
            | Self::Sync { .. }
            | Self::Secrets { .. }
            | Self::Infrastructure { .. }
            | Self::Runtime { .. }
            | Self::Tools { .. }
            | Self::Query { .. }
            | Self::Cache { .. }) => command.into_nested_command(environment),
            command @ (Self::Build { .. }
            | Self::Up { .. }
            | Self::Down { .. }
            | Self::Logs { .. }
            | Self::Ps { .. }
            | Self::Restart { .. }) => command.into_service_command(environment),
        }
    }

    fn into_general_command(self, environment: Option<String>) -> Command {
        match self {
            Self::Version { output_format } => Command::Version {
                format: output_format.to_string(),
            },
            Self::Info {
                path,
                package,
                meta,
            } => Command::Info {
                path,
                package,
                meta,
            },
            Self::Audit { path, package } => Command::Audit { path, package },
            Self::Exec {
                command,
                args,
                path,
                package,
            } => Command::Exec {
                path,
                package,
                command,
                args,
                environment,
            },
            Self::Fmt {
                path,
                package,
                fix,
                only,
            } => Command::Fmt {
                path,
                package,
                mode: if fix {
                    FormatMode::Fix
                } else {
                    FormatMode::Check
                },
                only: only.map(|s| s.split(',').map(|x| x.trim().to_string()).collect()),
                environment,
            },
            Self::Allow {
                path,
                package,
                note,
                yes,
            } => Command::Allow {
                path,
                package,
                note,
                yes,
            },
            Self::Deny { path, package } => Command::Deny { path, package },
            Self::Export {
                shell,
                path,
                package,
            } => Command::Export {
                shell,
                path,
                package,
            },
            Self::Ci(args) => Command::Ci { args },
            Self::Completions { shell } => Command::Completions { shell },
            _ => unreachable!("general command conversion called for another command family"),
        }
    }

    fn into_task_command(self, environment: Option<String>) -> Command {
        match self {
            Self::Task {
                name,
                path,
                package,
                labels,
                output_format,
                tui,
                interactive,
                help,
                skip_dependencies,
                continue_on_error,
                dry_run,
                affected,
                from,
                events_socket: _,
                graph,
                graph_format,
                mark_affected,
                dependents,
                output_style: _,
                run_id: _,
                task_args,
            } => Command::Task {
                path,
                package,
                name,
                labels,
                environment,
                format: output_format.map_or(String::new(), |f| f.to_string()),
                tui,
                interactive,
                help,
                skip_dependencies,
                continue_on_error,
                dry_run: if dry_run {
                    cuenv_core::DryRun::Yes
                } else {
                    cuenv_core::DryRun::No
                },
                affected,
                from,
                graph: graph.then(|| GraphOptions {
                    format: graph_format.unwrap_or_default(),
                    direction: if dependents {
                        GraphDirection::Dependents
                    } else {
                        GraphDirection::Dependencies
                    },
                    marks: if mark_affected {
                        AffectedMarks::On
                    } else {
                        AffectedMarks::Off
                    },
                }),
                task_args,
            },
            _ => unreachable!("task command conversion called for another command family"),
        }
    }

    fn into_nested_command(self, environment: Option<String>) -> Command {
        match self {
            Self::Env { subcommand } => env_command(subcommand, environment),
            Self::Shell { subcommand } => match subcommand {
                ShellCommands::Init { shell } => Command::ShellInit { shell },
                ShellCommands::Session { current } => Command::ShellSession { current },
                ShellCommands::Refresh => Command::ShellRefresh,
            },
            Self::Changeset { subcommand } => changeset_command(subcommand),
            Self::Release { subcommand } => release_command(subcommand),
            Self::Migrate { subcommand } => match subcommand {
                MigrateCommands::Env {
                    path,
                    package,
                    write,
                    schema,
                } => Command::MigrateEnv {
                    path,
                    package,
                    schema,
                    dry_run: if write {
                        cuenv_core::DryRun::No
                    } else {
                        cuenv_core::DryRun::Yes
                    },
                },
            },
            Self::Sync {
                subcommand,
                path,
                package,
                dry_run,
                check,
                all,
            } => sync_command(SyncCommandInput {
                subcommand,
                path,
                package,
                flags: SyncFlags {
                    dry_run,
                    check,
                    all,
                },
            }),
            Self::Secrets { subcommand } => secrets_command(&subcommand),
            Self::Infrastructure { subcommand } => infrastructure_command(subcommand, environment),
            Self::Runtime { subcommand } => runtime_command(subcommand),
            Self::Tools { subcommand } => tools_command(&subcommand),
            Self::Query { subcommand } => Command::Query(query_request(subcommand)),
            Self::Cache { subcommand } => match subcommand {
                CacheCommands::Status {
                    path,
                    package,
                    output_format,
                } => Command::CacheStatus {
                    path,
                    package,
                    format: output_format.to_string(),
                },
                CacheCommands::Stats {
                    path,
                    output_format,
                } => Command::CacheStats {
                    path,
                    format: output_format.to_string(),
                },
                CacheCommands::Verify {
                    path,
                    repair,
                    output_format,
                } => Command::CacheVerify {
                    path,
                    repair,
                    format: output_format.to_string(),
                },
                CacheCommands::Gc {
                    path,
                    package,
                    max_size,
                    max_age,
                    dry_run,
                    output_format,
                } => Command::CacheGc {
                    path,
                    package,
                    max_size,
                    max_age,
                    dry_run,
                    format: output_format.to_string(),
                },
                CacheCommands::Prune {
                    path,
                    dry_run,
                    output_format,
                } => Command::CachePrune {
                    path,
                    dry_run,
                    format: output_format.to_string(),
                },
                CacheCommands::Inspect {
                    digest,
                    path,
                    output_format,
                } => Command::CacheInspect {
                    digest,
                    path,
                    format: output_format.to_string(),
                },
                CacheCommands::Diff {
                    left,
                    right,
                    path,
                    output_format,
                } => Command::CacheDiff {
                    left,
                    right,
                    path,
                    format: output_format.to_string(),
                },
            },
            _ => unreachable!("nested command conversion called for another command family"),
        }
    }

    fn into_service_command(self, environment: Option<String>) -> Command {
        match self {
            Self::Build {
                names,
                path,
                package,
                labels,
            } => Command::Build {
                path,
                package,
                names,
                labels,
            },
            Self::Up {
                services,
                path,
                package,
                labels,
            } => Command::Up {
                path,
                package,
                services,
                labels,
                environment,
            },
            Self::Down {
                services,
                path,
                package,
            } => Command::Down {
                path,
                package,
                services,
            },
            Self::Logs {
                services,
                path,
                package,
                follow,
                lines,
            } => Command::Logs {
                path,
                package,
                services,
                follow,
                lines,
            },
            Self::Ps {
                path,
                package,
                output_format,
            } => Command::Ps {
                path,
                package,
                output_format,
            },
            Self::Restart {
                services,
                path,
                package,
            } => Command::Restart {
                path,
                package,
                services,
            },
            _ => unreachable!("service command conversion called for another command family"),
        }
    }
}

fn env_command(subcommand: EnvCommands, environment: Option<String>) -> Command {
    match subcommand {
        EnvCommands::Recover {
            list,
            directory_key,
            instance_hash,
            run_id,
            drained,
        } => Command::EnvRecover {
            list,
            directory_key,
            instance_hash,
            run_id,
            drained,
        },
        EnvCommands::Print {
            path,
            package,
            output_format,
            task,
            exec,
            shell,
        } => Command::EnvPrint {
            path,
            package,
            format: output_format.to_string(),
            environment,
            consumer: match (task, exec, shell) {
                (Some(task), _, _) => Some(PrintConsumer::Task(task)),
                (_, Some(command), _) => Some(PrintConsumer::Exec(command)),
                (_, _, true) => Some(PrintConsumer::Shell),
                _ => None,
            },
        },
        EnvCommands::Load { path, package } => Command::EnvLoad { path, package },
        EnvCommands::Status {
            path,
            package,
            wait,
            timeout,
            output_format,
        } => Command::EnvStatus {
            path,
            package,
            wait,
            timeout,
            format: output_format,
        },
        EnvCommands::Inspect { path, package } => Command::EnvInspect { path, package },
        EnvCommands::Check {
            path,
            package,
            shell,
        } => Command::EnvCheck {
            path,
            package,
            shell,
        },
        EnvCommands::List {
            path,
            package,
            output_format,
        } => Command::EnvList {
            path,
            package,
            format: output_format.to_string(),
        },
    }
}

fn changeset_command(subcommand: ChangesetCommands) -> Command {
    match subcommand {
        ChangesetCommands::Add {
            path,
            summary,
            description,
            packages,
        } => Command::ChangesetAdd {
            path,
            summary,
            description,
            packages: parse_changeset_packages(&packages),
        },
        ChangesetCommands::Status { path, json } => Command::ChangesetStatus { path, json },
        ChangesetCommands::FromCommits { path, since } => {
            Command::ChangesetFromCommits { path, since }
        }
    }
}

fn parse_changeset_packages(packages: &[String]) -> Vec<(String, String)> {
    packages
        .iter()
        .filter_map(|package| package.split_once(':'))
        .map(|(name, bump)| (name.to_string(), bump.to_string()))
        .collect()
}

fn release_command(subcommand: ReleaseCommands) -> Command {
    match subcommand {
        ReleaseCommands::Prepare {
            path,
            since,
            dry_run,
            branch,
            version,
            no_pr,
        } => {
            if no_pr {
                tracing::warn!(
                    "`--no-pr` is deprecated and has no effect: `cuenv release prepare` \
                     commits to the release branch and never opens a pull request"
                );
            }
            Command::ReleasePrepare {
                path,
                since,
                dry_run: if dry_run {
                    cuenv_core::DryRun::Yes
                } else {
                    cuenv_core::DryRun::No
                },
                branch,
                version,
            }
        }
        ReleaseCommands::Version { path, dry_run } => Command::ReleaseVersion {
            path,
            dry_run: if dry_run {
                cuenv_core::DryRun::Yes
            } else {
                cuenv_core::DryRun::No
            },
        },
        ReleaseCommands::Publish { path, dry_run } => Command::ReleasePublish {
            path,
            dry_run: if dry_run {
                cuenv_core::DryRun::Yes
            } else {
                cuenv_core::DryRun::No
            },
        },
        ReleaseCommands::Binaries {
            path,
            dry_run,
            backend,
            build_only,
            package_only,
            publish_only,
            target,
            version,
            dist,
        } => Command::ReleaseBinaries {
            path,
            dry_run: if dry_run {
                cuenv_core::DryRun::Yes
            } else {
                cuenv_core::DryRun::No
            },
            backends: backend,
            build_only,
            package_only,
            publish_only,
            targets: target,
            version,
            dist,
        },
        ReleaseCommands::Verify { files } => Command::ReleaseVerify { files },
        ReleaseCommands::Check {
            path,
            version,
            offline,
        } => Command::ReleaseCheck {
            path,
            version,
            ci: if offline {
                crate::commands::release::CiCheck::Skip
            } else {
                crate::commands::release::CiCheck::Run
            },
        },
        ReleaseCommands::Cue {
            path,
            dry_run,
            version,
            engine,
            files,
        } => Command::ReleaseCue {
            engine: match engine {
                super::subcommands::CueEngineArg::Rscue => cuenv_release::CueEngine::Rscue,
                super::subcommands::CueEngineArg::Cue => cuenv_release::CueEngine::Cue,
            },
            listing: if files {
                cuenv_release::FileListing::Paths
            } else {
                cuenv_release::FileListing::Count
            },
            path,
            dry_run: if dry_run {
                cuenv_core::DryRun::Yes
            } else {
                cuenv_core::DryRun::No
            },
            version,
        },
        ReleaseCommands::Homebrew {
            path,
            dry_run,
            version,
        } => Command::ReleaseHomebrew {
            path,
            dry_run: if dry_run {
                cuenv_core::DryRun::Yes
            } else {
                cuenv_core::DryRun::No
            },
            version,
        },
    }
}

struct SyncCommandInput {
    subcommand: Option<SyncCommands>,
    path: String,
    package: String,
    flags: SyncFlags,
}

#[derive(Clone, Copy)]
struct SyncFlags {
    dry_run: bool,
    check: bool,
    all: bool,
}

impl SyncFlags {
    fn combined(self, subcommand: Self) -> Self {
        Self {
            dry_run: self.dry_run || subcommand.dry_run,
            check: self.check || subcommand.check,
            all: self.all || subcommand.all,
        }
    }

    fn mode(self) -> SyncMode {
        if self.check {
            SyncMode::Check
        } else if self.dry_run {
            SyncMode::DryRun
        } else {
            SyncMode::Write
        }
    }

    fn scope(self) -> SyncScope {
        if self.all {
            SyncScope::Workspace
        } else {
            SyncScope::Path
        }
    }
}

struct SyncResolution {
    provider_name: Option<String>,
    path: String,
    package: String,
    flags: SyncFlags,
    show_diff: bool,
    ci_provider: Option<String>,
    update_tools: Option<Vec<String>>,
}

fn sync_command(input: SyncCommandInput) -> Command {
    let resolution = resolve_sync_command(input);
    Command::Sync {
        subcommand: resolution.provider_name,
        path: resolution.path,
        package: resolution.package,
        mode: resolution.flags.mode(),
        scope: resolution.flags.scope(),
        show_diff: resolution.show_diff,
        ci_provider: resolution.ci_provider,
        update_tools: resolution.update_tools,
    }
}

fn resolve_sync_command(input: SyncCommandInput) -> SyncResolution {
    let SyncCommandInput {
        subcommand,
        path: base_path,
        package: base_package,
        flags,
    } = input;

    match subcommand {
        Some(SyncCommands::Lock {
            path,
            package,
            dry_run,
            check,
            all,
            update,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "lock",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: update.map(filter_update_tools),
        }),
        Some(SyncCommands::Codegen {
            path,
            package,
            dry_run,
            check,
            diff,
            all,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "codegen",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: diff,
            ci_provider: None,
            update_tools: None,
        }),
        Some(SyncCommands::Ci {
            path,
            package,
            dry_run,
            check,
            all,
            provider,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "ci",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: provider,
            update_tools: None,
        }),
        Some(SyncCommands::Vcs {
            path,
            package,
            dry_run,
            check,
            all,
            update,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "vcs",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: update.map(filter_update_tools),
        }),
        Some(SyncCommands::Rules {
            path,
            package,
            dry_run,
            check,
            all,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "rules",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: None,
        }),
        Some(SyncCommands::GitHooks {
            path,
            package,
            dry_run,
            check,
            all,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "git-hooks",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: None,
        }),
        Some(SyncCommands::Scripts {
            path,
            package,
            dry_run,
            check,
            all,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "scripts",
            path: effective_path(&base_path, path),
            package: effective_package(&base_package, package),
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: None,
        }),
        Some(SyncCommands::Infrastructure {
            path,
            dry_run,
            check,
        }) => sync_provider_resolution(SyncProviderInput {
            provider_name: "infrastructure",
            path: effective_path(&base_path, path),
            package: base_package,
            flags: flags.combined(SyncFlags {
                dry_run,
                check,
                all: false,
            }),
            show_diff: false,
            ci_provider: None,
            update_tools: None,
        }),
        None => SyncResolution {
            provider_name: None,
            path: base_path,
            package: base_package,
            flags,
            show_diff: false,
            ci_provider: None,
            update_tools: None,
        },
    }
}

fn effective_path(base_path: &str, subcommand_path: String) -> String {
    if subcommand_path == "." {
        base_path.to_string()
    } else {
        subcommand_path
    }
}

fn effective_package(base_package: &str, subcommand_package: String) -> String {
    if subcommand_package == "cuenv" {
        base_package.to_string()
    } else {
        subcommand_package
    }
}

struct SyncProviderInput {
    provider_name: &'static str,
    path: String,
    package: String,
    flags: SyncFlags,
    show_diff: bool,
    ci_provider: Option<String>,
    update_tools: Option<Vec<String>>,
}

fn sync_provider_resolution(input: SyncProviderInput) -> SyncResolution {
    SyncResolution {
        provider_name: Some(input.provider_name.to_string()),
        path: input.path,
        package: input.package,
        flags: input.flags,
        show_diff: input.show_diff,
        ci_provider: input.ci_provider,
        update_tools: input.update_tools,
    }
}

fn filter_update_tools(names: Vec<String>) -> Vec<String> {
    names.into_iter().filter(|name| !name.is_empty()).collect()
}

fn infrastructure_command(
    subcommand: InfrastructureCommands,
    environment: Option<String>,
) -> Command {
    use super::{InfrastructureProviderCommands, InfrastructureStateCommands};
    use crate::commands::infrastructure::{
        ConfirmationPolicy, FenceRelease, Identity, InfrastructureAction, LockListing,
        MigrateRequest, MigrationDirection, MigrationMaintenance, MigrationPhysicalIdentities,
        MigrationScope, ProviderAction, RenameSource, SeparateState, SourceEnvironment,
        SourceUpgrade, StateAction, UnlockScope,
    };
    use cuenv_infrastructure::{BackendMismatch, ChangedRecord, RecoverOverrides};
    let identity = |new_identity: bool| {
        if new_identity {
            Identity::New
        } else {
            Identity::Detect
        }
    };
    let confirmation = |yes: bool| {
        if yes {
            ConfirmationPolicy::AssumeYes
        } else {
            ConfirmationPolicy::Prompt
        }
    };
    let (path, package, action) = match subcommand {
        InfrastructureCommands::Init { path } => {
            return Command::Sync {
                subcommand: Some("infrastructure".to_string()),
                path,
                package: "cuenv".to_string(),
                mode: SyncMode::Write,
                scope: SyncScope::Path,
                show_diff: false,
                ci_provider: None,
                update_tools: None,
            };
        }
        InfrastructureCommands::Provider { subcommand, path } => {
            return Command::InfrastructureProvider {
                path,
                action: match subcommand {
                    InfrastructureProviderCommands::Add { release } => {
                        ProviderAction::Add { release }
                    }
                    InfrastructureProviderCommands::Remove { source } => {
                        ProviderAction::Remove { source }
                    }
                },
            };
        }
        InfrastructureCommands::Plan { path, package } => {
            (path, package, InfrastructureAction::Plan)
        }
        InfrastructureCommands::Apply {
            path,
            package,
            yes,
            allow_separate_state,
            new_identity,
            expect_plan,
        } => (
            path,
            package,
            InfrastructureAction::Apply {
                confirmation: confirmation(yes),
                expected_plan: expect_plan,
                separate_state: if allow_separate_state {
                    SeparateState::Allow
                } else {
                    SeparateState::Refuse
                },
                identity: identity(new_identity),
            },
        ),
        InfrastructureCommands::Import {
            address,
            identifier,
            path,
            package,
            new_identity,
        } => (
            path,
            package,
            InfrastructureAction::Import {
                address,
                identifier,
                identity: identity(new_identity),
            },
        ),
        InfrastructureCommands::Destroy {
            path,
            package,
            yes,
            new_identity,
        } => (
            path,
            package,
            InfrastructureAction::Destroy {
                confirmation: confirmation(yes),
                identity: identity(new_identity),
            },
        ),
        InfrastructureCommands::State {
            subcommand,
            path,
            package,
        } => (
            path,
            package,
            InfrastructureAction::State(match subcommand {
                None | Some(InfrastructureStateCommands::List) => StateAction::List,
                Some(InfrastructureStateCommands::Locks { all }) => StateAction::Locks(if all {
                    LockListing::All
                } else {
                    LockListing::Module
                }),
                Some(InfrastructureStateCommands::Pull) => StateAction::Pull,
                Some(InfrastructureStateCommands::Restore { serial, yes }) => {
                    StateAction::Restore {
                        serial,
                        confirmation: confirmation(yes),
                    }
                }
                Some(InfrastructureStateCommands::Migrate {
                    confirm_maintenance,
                    source_physical_identity,
                    target_physical_identity,
                    all,
                    upgrade_source,
                    rollback,
                    copy_back,
                }) => StateAction::Migrate(MigrateRequest {
                    maintenance: if confirm_maintenance {
                        MigrationMaintenance::Confirmed
                    } else {
                        MigrationMaintenance::Unconfirmed
                    },
                    physical_identities: source_physical_identity
                        .zip(target_physical_identity)
                        .map(|(source, target)| MigrationPhysicalIdentities { source, target }),
                    scope: if all {
                        MigrationScope::All
                    } else {
                        MigrationScope::Selected
                    },
                    direction: match (rollback, copy_back) {
                        (false, _) => MigrationDirection::Forward,
                        (true, false) => MigrationDirection::Rollback,
                        (true, true) => MigrationDirection::CopyBack,
                    },
                    source_upgrade: if upgrade_source {
                        SourceUpgrade::Allow
                    } else {
                        SourceUpgrade::Refuse
                    },
                }),
                Some(InfrastructureStateCommands::Rename {
                    from_project,
                    from_package,
                    from_env,
                    from_no_env,
                }) => StateAction::Rename(RenameSource {
                    project: from_project,
                    package: from_package,
                    environment: match (from_env, from_no_env) {
                        (Some(name), _) => SourceEnvironment::Named(name),
                        (None, true) => SourceEnvironment::Unselected,
                        (None, false) => SourceEnvironment::Selected,
                    },
                }),
                Some(InfrastructureStateCommands::Remove { address }) => {
                    StateAction::Remove { address }
                }
                Some(InfrastructureStateCommands::Recover {
                    force,
                    accept_backend,
                }) => StateAction::Recover {
                    overrides: RecoverOverrides {
                        changed_record: if force {
                            ChangedRecord::Overwrite
                        } else {
                            ChangedRecord::Refuse
                        },
                        backend: if accept_backend {
                            BackendMismatch::Accept
                        } else {
                            BackendMismatch::Refuse
                        },
                    },
                },
                Some(InfrastructureStateCommands::Adopt) => StateAction::Adopt,
            }),
        ),
        InfrastructureCommands::Unlock {
            path,
            package,
            lock_identifier,
            module,
            project,
            migration_fence,
        } => (
            path,
            package,
            InfrastructureAction::Unlock {
                lock_identifier,
                scope: UnlockScope {
                    module_path: module,
                    project,
                },
                fence: if migration_fence {
                    FenceRelease::Allow
                } else {
                    FenceRelease::Refuse
                },
            },
        ),
    };
    Command::Infrastructure {
        path,
        package,
        action,
        environment,
        diagnostics: crate::commands::infrastructure::CueDiagnostics::default(),
    }
}

fn secrets_command(subcommand: &SecretsCommands) -> Command {
    match subcommand {
        SecretsCommands::Setup { provider } => Command::SecretsSetup {
            provider: *provider,
        },
    }
}

fn runtime_command(subcommand: RuntimeCommands) -> Command {
    match subcommand {
        RuntimeCommands::Oci { subcommand } => match subcommand {
            OciCommands::Activate => Command::RuntimeOciActivate,
        },
    }
}

fn tools_command(subcommand: &ToolsCommands) -> Command {
    match subcommand {
        ToolsCommands::Download => Command::ToolsDownload,
        ToolsCommands::Activate => Command::ToolsActivate,
        ToolsCommands::List => Command::ToolsList,
    }
}

fn query_request(subcommand: QueryCommands) -> QueryRequest {
    match subcommand {
        QueryCommands::Projects {
            path,
            package,
            name,
            affected,
            from,
        } => QueryRequest {
            path,
            package,
            target: QueryTarget::Projects(ProjectFilter {
                name,
                affected: affected.then_some(AffectedBase { from }),
            }),
        },
        QueryCommands::Tasks {
            path,
            package,
            project,
            labels,
            name,
            affected,
            from,
        } => QueryRequest {
            path,
            package,
            target: QueryTarget::Tasks(TaskFilter {
                project,
                labels,
                name,
                affected: affected.then_some(AffectedBase { from }),
            }),
        },
    }
}
