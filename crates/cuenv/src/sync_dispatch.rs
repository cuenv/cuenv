use crate::app;
use cuenv::cli::{self, CliError, OkEnvelope, OutputFormat};
use cuenv::commands::{self, Command};
use tracing::instrument;

#[derive(Clone, Copy)]
enum JsonEnvelopeField {
    Message,
    Result,
    Script,
    Status,
}

struct InfoSyncRequest {
    path: Option<String>,
    package: String,
    meta: bool,
}

struct AuditSyncRequest {
    path: Option<String>,
    package: String,
}

struct EnvStatusSyncRequest {
    path: String,
    package: String,
    format: cli::StatusFormat,
}

struct EnvPrintSyncRequest {
    path: String,
    package: String,
    format: String,
    environment: Option<String>,
    consumer: Option<commands::env::PrintConsumer>,
}

struct EnvListSyncRequest {
    path: String,
    package: String,
    format: String,
}

struct FmtSyncRequest {
    path: String,
    package: String,
    mode: commands::sync::FormatMode,
    only: Option<Vec<String>>,
    environment: Option<String>,
}

struct ExportSyncRequest {
    shell: Option<String>,
    path: String,
    package: String,
}

pub fn execute_sync_command(command: Command, json_format: OutputFormat) -> Result<(), CliError> {
    app::warn_for_schema_cli_mismatch(&command)?;

    match command {
        Command::Version { format: _ } => {
            execute_version_command();
            Ok(())
        }
        Command::Info {
            path,
            package,
            meta,
        } => execute_info_command(
            InfoSyncRequest {
                path,
                package,
                meta,
            },
            json_format,
        ),
        Command::Audit { path, package } => {
            execute_audit_command(AuditSyncRequest { path, package }, json_format)
        }
        Command::ShellInit { shell } => execute_shell_init_command(shell, json_format),
        Command::ShellSession { current } => print_enveloped_or_text(
            JsonEnvelopeField::Result,
            &if current {
                commands::hooks::required_hook_session().map_err(CliError::from)?
            } else {
                uuid::Uuid::new_v4()
            }
            .to_string(),
            json_format,
        ),
        Command::ShellRefresh => Err(CliError::other(
            "Shell refresh must run through initialized shell integration",
        )),
        command @ (Command::EnvStatus { wait: false, .. }
        | Command::EnvPrint { .. }
        | Command::EnvList { .. }) => execute_env_command(command, json_format),
        command @ (Command::ChangesetAdd { .. }
        | Command::ChangesetStatus { .. }
        | Command::ChangesetFromCommits { .. }) => execute_changeset_command(command, json_format),
        command @ (Command::ReleasePrepare { .. }
        | Command::ReleaseVersion { .. }
        | Command::ReleasePublish { .. }) => execute_release_command(command, json_format),
        Command::Completions { shell } => {
            cli::generate_completions(shell);
            Ok(())
        }
        Command::SecretsSetup { provider } => commands::secrets::execute_secrets_setup(provider),
        Command::ToolsList => commands::tools::execute_tools_list(),
        Command::MigrateEnv {
            path,
            package,
            dry_run,
            schema,
        } => execute_migrate_env_command(&commands::migrate::MigrateEnvOptions {
            path: path.as_str().into(),
            package,
            dry_run,
            schema: schema.map(Into::into),
        }),
        Command::Fmt {
            path,
            package,
            mode,
            only,
            environment,
        } => execute_fmt_command(FmtSyncRequest {
            path,
            package,
            mode,
            only,
            environment,
        }),
        Command::Export {
            shell,
            path,
            package,
        } => execute_export_command(ExportSyncRequest {
            shell,
            path,
            package,
        }),
        _ => Err(CliError::other(
            "Internal error: async command reached sync path",
        )),
    }
}

fn execute_migrate_env_command(
    options: &commands::migrate::MigrateEnvOptions,
) -> Result<(), CliError> {
    let outcome = commands::migrate::execute_migrate_env(options).map_err(CliError::from)?;
    cuenv_events::println_redacted(&outcome.report);
    if outcome.incomplete {
        return Err(CliError::other(
            "the migration is not complete: see NOT MIGRATED and INCOMPLETE in the report above",
        ));
    }
    Ok(())
}

fn execute_version_command() {
    let version_info = commands::version::get_version_info();
    cuenv_events::println_redacted(&version_info);
}

fn execute_info_command(
    request: InfoSyncRequest,
    json_format: OutputFormat,
) -> Result<(), CliError> {
    let InfoSyncRequest {
        path,
        package,
        meta,
    } = request;
    let options = commands::info::InfoOptions {
        path: path.as_deref(),
        package: &package,
        json_output: json_format.is_json(),
        with_meta: meta,
    };

    match commands::info::execute_info(options) {
        Ok(output) => {
            cuenv_events::print_redacted(&output);
            Ok(())
        }
        Err(e) => Err(CliError::eval_with_help(
            format!("Info command failed: {e}"),
            "Check that you are in a CUE module with valid env.cue files",
        )),
    }
}

fn execute_audit_command(
    request: AuditSyncRequest,
    json_format: OutputFormat,
) -> Result<(), CliError> {
    let AuditSyncRequest { path, package } = request;
    let options = commands::audit::AuditOptions {
        path: path.as_deref(),
        package: &package,
        json_output: json_format.is_json(),
    };

    match commands::audit::execute_audit(options) {
        Ok(outcome) => {
            cuenv_events::print_redacted(&outcome.output);
            if outcome.any_not_evaluated {
                Err(CliError::ChildExit { code: 1 })
            } else {
                Ok(())
            }
        }
        Err(e) => Err(CliError::eval_with_help(
            format!("Audit command failed: {e}"),
            "Check that you are in a CUE module with valid env.cue files",
        )),
    }
}

#[instrument(name = "cuenv_execute_shell_init_sync")]
fn execute_shell_init_command(
    shell: cli::ShellType,
    json_format: OutputFormat,
) -> Result<(), CliError> {
    let output = commands::hooks::execute_shell_init(shell);
    print_enveloped_or_text(JsonEnvelopeField::Script, &output, json_format)
}

fn execute_env_command(command: Command, json_format: OutputFormat) -> Result<(), CliError> {
    match command {
        Command::EnvStatus {
            path,
            package,
            wait: false,
            format,
            ..
        } => execute_env_status_command(
            EnvStatusSyncRequest {
                path,
                package,
                format,
            },
            json_format,
        ),
        Command::EnvPrint {
            path,
            package,
            format,
            environment,
            consumer,
        } => execute_env_print_command(EnvPrintSyncRequest {
            path,
            package,
            format,
            environment,
            consumer,
        }),
        Command::EnvList {
            path,
            package,
            format,
        } => execute_env_list_command(EnvListSyncRequest {
            path,
            package,
            format,
        }),
        _ => unreachable!("sync env dispatch called for another command family"),
    }
}

fn execute_env_status_command(
    request: EnvStatusSyncRequest,
    json_format: OutputFormat,
) -> Result<(), CliError> {
    let EnvStatusSyncRequest {
        path,
        package,
        format,
    } = request;
    match commands::hooks::execute_env_status_sync(&path, &package, format) {
        Ok(output) => print_enveloped_or_text(JsonEnvelopeField::Status, &output, json_format),
        Err(e) => Err(CliError::eval_with_help(
            format!("Env status failed: {e}"),
            "Check that your env.cue file exists",
        )),
    }
}

fn execute_env_print_command(request: EnvPrintSyncRequest) -> Result<(), CliError> {
    let EnvPrintSyncRequest {
        path,
        package,
        format,
        environment,
        consumer,
    } = request;
    current_thread_runtime()?.block_on(async {
        let executor = app::create_executor(&package);
        match commands::env::execute_env_print(
            &path,
            commands::env::EnvPrintOptions {
                format: &format,
                environment: environment.as_deref(),
                consumer: consumer.as_ref(),
            },
            &executor,
        )
        .await
        {
            Ok(result) => {
                cuenv_events::println_redacted(&result);
                Ok(())
            }
            Err(e) => {
                let cli_err: CliError = e.into();
                Err(cli_err.with_default_help("Check your CUE files and package configuration"))
            }
        }
    })
}

fn execute_env_list_command(request: EnvListSyncRequest) -> Result<(), CliError> {
    let EnvListSyncRequest {
        path,
        package,
        format,
    } = request;
    current_thread_runtime()?.block_on(async {
        let executor = app::create_executor(&package);
        match commands::env::execute_env_list(&path, &format, &executor).await {
            Ok(result) => {
                cuenv_events::println_redacted(&result);
                Ok(())
            }
            Err(e) => {
                let cli_err: CliError = e.into();
                Err(cli_err.with_default_help("Check your CUE files and package configuration"))
            }
        }
    })
}

fn execute_changeset_command(command: Command, json_format: OutputFormat) -> Result<(), CliError> {
    match command {
        Command::ChangesetAdd {
            path,
            summary,
            description,
            packages,
        } => match commands::release::execute_changeset_add(
            &path,
            &packages,
            commands::release::ChangesetDescription {
                summary: summary.as_deref(),
                description: description.as_deref(),
            },
        ) {
            Ok(output) => print_enveloped_or_text(JsonEnvelopeField::Message, &output, json_format),
            Err(e) => Err(CliError::eval_with_help(
                format!("Changeset add failed: {e}"),
                "Check package names and bump types (major, minor, patch)",
            )),
        },
        Command::ChangesetStatus { path, json } => {
            let merged_format = if json || json_format.is_json() {
                OutputFormat::Json
            } else {
                OutputFormat::Text
            };
            match commands::release::execute_changeset_status_with_format(&path, merged_format) {
                Ok(output) => {
                    cuenv_events::println_redacted(&output);
                    Ok(())
                }
                Err(e) => Err(CliError::eval_with_help(
                    format!("Changeset status failed: {e}"),
                    "Check that the path is valid",
                )),
            }
        }
        Command::ChangesetFromCommits { path, since } => {
            match commands::release::execute_changeset_from_commits(&path, since.as_deref()) {
                Ok(output) => {
                    print_enveloped_or_text(JsonEnvelopeField::Message, &output, json_format)
                }
                Err(e) => Err(CliError::eval_with_help(
                    format!("Changeset from-commits failed: {e}"),
                    "Check that the path is a valid git repository",
                )),
            }
        }
        _ => unreachable!("sync changeset dispatch called for another command family"),
    }
}

fn execute_release_command(command: Command, json_format: OutputFormat) -> Result<(), CliError> {
    match command {
        Command::ReleasePrepare {
            path,
            since,
            dry_run,
            branch,
            version,
        } => {
            let opts = commands::release::ReleasePrepareOptions {
                path,
                since,
                dry_run,
                branch,
                version,
            };
            match commands::release::execute_release_prepare(&opts) {
                Ok(output) => {
                    print_enveloped_or_text(JsonEnvelopeField::Result, &output, json_format)
                }
                Err(e) => Err(CliError::eval_with_help(
                    format!("Release prepare failed: {e}"),
                    "Check git history and workspace configuration",
                )),
            }
        }
        Command::ReleaseVersion { path, dry_run } => {
            match commands::release::execute_release_version(&path, dry_run) {
                Ok(output) => {
                    print_enveloped_or_text(JsonEnvelopeField::Result, &output, json_format)
                }
                Err(e) => Err(CliError::eval_with_help(
                    format!("Release version failed: {e}"),
                    "Create changesets first with 'cuenv changeset add'",
                )),
            }
        }
        Command::ReleasePublish { path, dry_run } => {
            let format = if json_format.is_json() {
                commands::release::OutputFormat::Json
            } else {
                commands::release::OutputFormat::Human
            };
            match commands::release::execute_release_publish(&path, dry_run, format) {
                Ok(output) => {
                    print_enveloped_or_text(JsonEnvelopeField::Result, &output, json_format)
                }
                Err(e) => Err(CliError::eval_with_help(
                    format!("Release publish failed: {e}"),
                    "Check that packages are ready for publishing",
                )),
            }
        }
        _ => unreachable!("sync release dispatch called for another command family"),
    }
}

fn execute_fmt_command(request: FmtSyncRequest) -> Result<(), CliError> {
    let FmtSyncRequest {
        path,
        package,
        mode,
        only,
        environment,
    } = request;
    // Formatters run in the project environment, which `cuenv exec` resolves
    // asynchronously (runtime, tools, secrets).
    let executor = app::create_executor(&package);
    let fmt_request = commands::fmt::FmtRequest {
        path: &path,
        package: &package,
        mode,
        only: only.as_deref(),
        environment_override: environment.as_deref(),
    };
    let result =
        current_thread_runtime()?.block_on(commands::fmt::execute_fmt(fmt_request, &executor));
    match result {
        Ok(output) => {
            cuenv_events::println_redacted(&output);
            Ok(())
        }
        Err(e) => Err(CliError::eval_with_help(
            format!("Format failed: {e}"),
            "Check your formatters configuration in env.cue",
        )),
    }
}

fn execute_export_command(request: ExportSyncRequest) -> Result<(), CliError> {
    let ExportSyncRequest {
        shell,
        path,
        package,
    } = request;
    match commands::export::execute_export_sync(shell.as_deref(), &path, &package) {
        Ok(Some(output)) => {
            cuenv_events::print_redacted(&output);
            Ok(())
        }
        Ok(None) => current_thread_runtime()?.block_on(async {
            match commands::export::execute_export(
                &path,
                &package,
                commands::export::ExportOptions {
                    shell_type: shell.as_deref(),
                    executor: None,
                },
            )
            .await
            {
                Ok(result) => {
                    cuenv_events::print_redacted(&result);
                    Ok(())
                }
                Err(e) => {
                    let cli_err: CliError = e.into();
                    Err(cli_err.with_default_help("Check your CUE configuration"))
                }
            }
        }),
        Err(e) => {
            let cli_err: CliError = e.into();
            Err(cli_err.with_default_help("Check your CUE configuration"))
        }
    }
}

fn print_enveloped_or_text(
    field: JsonEnvelopeField,
    output: &str,
    json_format: OutputFormat,
) -> Result<(), CliError> {
    if !json_format.is_json() {
        cuenv_events::println_redacted(output);
        return Ok(());
    }

    let payload = match field {
        JsonEnvelopeField::Message => serde_json::json!({ "message": output }),
        JsonEnvelopeField::Result => serde_json::json!({ "result": output }),
        JsonEnvelopeField::Script => serde_json::json!({ "script": output }),
        JsonEnvelopeField::Status => serde_json::json!({ "status": output }),
    };
    let envelope = OkEnvelope::new(payload);
    match serde_json::to_string(&envelope) {
        Ok(json) => {
            cuenv_events::println_redacted(&json);
            Ok(())
        }
        Err(e) => Err(CliError::other(format!("JSON serialization failed: {e}"))),
    }
}

fn current_thread_runtime() -> Result<tokio::runtime::Runtime, CliError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::other(format!("Runtime error: {e}")))
}
