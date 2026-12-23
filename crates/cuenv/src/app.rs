//! Command dispatch and application lifecycle.

// Import everything from the library
use ::tracing::instrument;
use crossterm::ExecutableCommand;
use cuenv::LLMS_CONTENT;
use cuenv::cli::{self, CliError, EXIT_INTERRUPTED, EXIT_OK, OutputFormat};
use cuenv::commands::{self, Command, CommandExecutor};
use cuenv::tracing::{self, Level, TracingConfig, TracingFormat};
use cuenv_events::renderers::{CliRenderer, JsonRenderer};
use std::sync::Arc;

#[cfg(test)]
use super::oci_activate;
#[cfg(test)]
use super::oci_activate::activate_lockfile_artifacts;
use super::run_events::{Launcher, RunEvents, TaskEvents};
use super::{async_dispatch, hook_supervisor, process_hardening, sync_dispatch};

/// Main entry point - determines sync vs async execution path
pub fn run_main(hardening_error: Option<process_hardening::HardeningError>) {
    if let Some(error) = hardening_error {
        cuenv_events::eprintln_redacted(&format!("cuenv: warning: {error}"));
    }

    // Install the rustls crypto provider before any HTTP clients are created.
    // Required because reqwest uses `rustls-no-provider`, so the provider is ours to choose: aws-lc-rs,
    // which rustls recommends and which offers post-quantum key exchange that ring does not.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // Set up error handling first. Use direct redacted stderr output because
    // tracing infrastructure may be corrupted during a panic.
    // Restore terminal state before printing so the panic output isn't garbled
    // by leftover raw-mode / alt-screen state from a TUI that didn't drop cleanly.
    std::panic::set_hook(Box::new(|panic_info| {
        cleanup_terminal();
        cuenv_events::eprintln_redacted(&format!("Application panicked: {panic_info}"));
        cuenv_events::eprintln_redacted(
            "Internal error occurred. Run with RUST_LOG=debug for more information.",
        );
    }));

    // Register the values of cuenv's own resolver credentials for redaction
    // (exact names and prefixes such as `OP_SESSION_*`; the same table
    // `cuenv_secrets::RESOLVER_ENVIRONMENT_VARIABLES` decides what providers
    // never inherit). This ensures any output containing these values is
    // automatically redacted.
    cuenv_events::register_secrets(cuenv_secrets::resolver_credential_values(
        std::env::vars_os(),
    ));

    // Install the secret-registry factory before any path that could
    // resolve secrets (dynamic completions below may evaluate CUE modules).
    // Cheap: providers are initialized lazily on first resolution.
    cuenv::secret_registry::install();

    // Handle shell completion requests before command parsing
    if cli::try_complete() {
        std::process::exit(EXIT_OK);
    }

    // Check for special internal commands that always need async
    let args: Vec<_> = std::env::args_os().collect();

    // Hidden process-babysitter wrapper (primarily for macOS where
    // PR_SET_PDEATHSIG is unavailable). Exits directly without touching
    // the main CLI machinery.
    #[cfg(unix)]
    if args.len() > 1 && args[1] == "__supervise" {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        let code = commands::supervise::run(&rest);
        std::process::exit(code);
    }

    if args.len() > 1 && args[1] == "__hook-supervisor" {
        // Detach from the controlling terminal. This is done here instead of
        // via pre_exec in the parent to avoid fork-safety issues when the
        // parent is multi-threaded (Go runtime).
        #[cfg(unix)]
        {
            #[expect(
                unsafe_code,
                reason = "Required for POSIX process detachment via setsid()"
            )]
            // SAFETY: setsid takes no arguments and does not access Rust
            // memory. Failure (for example, as a session leader) is ignored.
            unsafe {
                libc::setsid();
            }
        }

        // The supervisor always needs tokio
        let policy = RunPolicy {
            interrupts: InterruptPolicy::Process,
            errors: OutputFormat::Text,
        };
        let exit_code = run_with_tokio(policy, None);
        std::process::exit(exit_code);
    }

    // macOS has no parent-death signal: tether every task process to this
    // cuenv through `__supervise`, so `kill -9` of cuenv stops its tasks.
    #[cfg(target_os = "macos")]
    if let Ok(executable) = std::env::current_exe() {
        cuenv_task_exec::supervise_tasks_with(executable);
    }

    // Parse CLI arguments synchronously to determine execution path
    let cli = cli::parse();

    let events = launcher(&cli).and_then(|launcher| {
        RunEvents::start(launcher)
            .inspect_err(warn_of_lost_events)
            .ok()
    });

    // Check if command needs async runtime
    let exit_code = if requires_async_runtime(&cli) {
        let policy = RunPolicy {
            interrupts: interrupt_policy(&cli),
            errors: error_format(&cli),
        };
        run_with_tokio(policy, events.as_ref().map(RunEvents::tasks))
    } else {
        run_sync(cli)
    };
    if let Some(Err(error)) = events.map(|events| events.finish(exit_code)) {
        warn_of_lost_events(&error);
    }
    std::process::exit(exit_code);
}

/// The `--events-socket` and `--run-id` of `cuenv task`.
fn launcher(cli: &cli::Cli) -> Option<Launcher> {
    let Some(cli::Commands::Task {
        events_socket: Some(socket),
        run_id,
        ..
    }) = &cli.command
    else {
        return None;
    };
    Some(Launcher {
        socket: socket.clone(),
        run_id: run_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
    })
}

/// The run goes on without its launcher.
fn warn_of_lost_events(error: &std::io::Error) {
    cuenv_events::eprintln_redacted(&format!(
        "cuenv: warning: cannot send events to --events-socket: {error}"
    ));
}

/// How a failed command reports its error: as JSON with `--json`, and for a
/// task listing asked for as JSON.
const fn error_format(cli: &cli::Cli) -> OutputFormat {
    let json_listing = match &cli.command {
        Some(cli::Commands::Task {
            name: None,
            labels,
            output_format: Some(OutputFormat::Json),
            ..
        }) => labels.is_empty(),
        _ => false,
    };
    if cli.json || json_listing {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    }
}

/// How the runtime reacts to what can end a command early.
#[derive(Debug, Clone, Copy)]
struct RunPolicy {
    interrupts: InterruptPolicy,
    errors: OutputFormat,
}

/// Who handles SIGINT (and, for commands that own them, SIGTERM, SIGHUP and SIGQUIT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptPolicy {
    /// The process: the first Ctrl-C terminates child processes and exits.
    Process,
    /// The command itself, for its whole run. `cuenv infrastructure` must
    /// finish recording the resource in flight and release its state lock,
    /// so abandoning it on Ctrl-C would leak both.
    Command,
}

/// Decide from the parsed command line, before the runtime starts, who
/// owns interrupts.
const fn interrupt_policy(cli: &cli::Cli) -> InterruptPolicy {
    match &cli.command {
        Some(cli::Commands::Infrastructure {
            subcommand: cli::InfrastructureCommands::Init { .. },
        }) => InterruptPolicy::Process,
        Some(cli::Commands::Infrastructure { .. }) => InterruptPolicy::Command,
        _ => InterruptPolicy::Process,
    }
}

/// Create tokio runtime and run async path
fn run_with_tokio(policy: RunPolicy, events: Option<TaskEvents>) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            // Use direct redacted stderr output; tracing/event system is not
            // initialized at this point in startup.
            cuenv_events::eprintln_redacted(&format!(
                "Fatal error: Failed to create tokio runtime: {e}"
            ));
            return 1;
        }
    };

    rt.block_on(run(policy, events))
}

/// Determine if a command requires the async runtime
const fn requires_async_runtime(cli: &cli::Cli) -> bool {
    // Handle --llms flag (doesn't need async)
    if cli.llms {
        return false;
    }

    match &cli.command {
        None => false, // No subcommand - will show help/error
        Some(cmd) => match cmd {
            // Commands that DON'T need tokio (fast path)
            // Export uses sync fast path with lightweight runtime for performance
            // (shell prompt integration requires sub-10ms response time)
            cli::Commands::Version { .. }
            | cli::Commands::Info { .. }
            | cli::Commands::Audit { .. }
            | cli::Commands::Completions { .. }
            | cli::Commands::Changeset { .. }
            | cli::Commands::Secrets { .. }
            | cli::Commands::Export { .. }
            | cli::Commands::Migrate { .. }
            | cli::Commands::Fmt { .. } => false,
            cli::Commands::Shell { subcommand } => match subcommand {
                cli::ShellCommands::Init { .. }
                | cli::ShellCommands::Session { .. }
                | cli::ShellCommands::Refresh => false,
            },
            cli::Commands::Release { subcommand } => match subcommand {
                // Version, Publish, and Prepare are sync (CUE/cargo/git operations)
                cli::ReleaseCommands::Version { .. }
                | cli::ReleaseCommands::Publish { .. }
                | cli::ReleaseCommands::Prepare { .. } => false,
                // Binaries needs async for HTTP/process execution
                cli::ReleaseCommands::Binaries { .. }
                | cli::ReleaseCommands::Check { .. }
                | cli::ReleaseCommands::Verify { .. }
                | cli::ReleaseCommands::Cue { .. }
                | cli::ReleaseCommands::Homebrew { .. } => true,
            },
            cli::Commands::Env { subcommand } => match subcommand {
                // env status without --wait, print, and list are sync (CUE evaluation is synchronous)
                cli::EnvCommands::Status { wait: false, .. }
                | cli::EnvCommands::Print { .. }
                | cli::EnvCommands::List { .. } => false,
                // Other env commands need async
                _ => true,
            },

            // Commands that NEED tokio
            cli::Commands::Task { .. }
            | cli::Commands::Exec { .. }
            | cli::Commands::Ci { .. }
            | cli::Commands::Build { .. }
            | cli::Commands::Allow { .. }
            | cli::Commands::Deny { .. }
            | cli::Commands::Sync { .. }
            | cli::Commands::Runtime { .. }
            | cli::Commands::Up { .. }
            | cli::Commands::Down { .. }
            | cli::Commands::Logs { .. }
            | cli::Commands::Ps { .. }
            | cli::Commands::Restart { .. }
            | cli::Commands::Infrastructure { .. }
            | cli::Commands::Query { .. }
            | cli::Commands::Cache { .. } => true,
            // Tools commands - download/activate need async, list is sync
            cli::Commands::Tools { subcommand } => match subcommand {
                cli::ToolsCommands::Download | cli::ToolsCommands::Activate => true,
                cli::ToolsCommands::List => false,
            },
        },
    }
}

/// Run synchronous commands without tokio runtime
/// This is the fast path for commands that don't need async
fn run_sync(cli: cli::Cli) -> i32 {
    // Set up signal handler for sync path
    let _ = ctrlc::set_handler(|| {
        // Terminate all child processes gracefully before exiting.
        // Need a mini runtime since terminate_all is async.
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(async {
                let registry = cuenv_task_exec::global_registry();
                registry
                    .terminate_all(std::time::Duration::from_secs(3))
                    .await;
            });
        }

        cleanup_terminal();
        std::process::exit(EXIT_INTERRUPTED);
    });

    // Initialize tracing for sync path (simpler than async path, no event bus needed)
    let log_level = match cli.level {
        tracing::LogLevel::Trace => Level::TRACE,
        tracing::LogLevel::Debug => Level::DEBUG,
        tracing::LogLevel::Info => Level::INFO,
        tracing::LogLevel::Warn => Level::WARN,
        tracing::LogLevel::Error => Level::ERROR,
    };
    let tracing_config = tracing::TracingConfig {
        format: if cli.json {
            tracing::TracingFormat::Json
        } else {
            tracing::TracingFormat::Pretty
        },
        level: log_level,
        ..Default::default()
    };
    // Ignore error if tracing already initialized (e.g., in tests)
    let _ = tracing::init_tracing(tracing_config);

    // Handle --llms flag
    if cli.llms {
        cuenv_events::print_redacted(LLMS_CONTENT);
        return EXIT_OK;
    }

    let json_format = if cli.json {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    };

    // Ensure a subcommand was provided
    let cue_diagnostics = cli.cue_diagnostics();
    let Some(cli_command) = cli.command else {
        cuenv::cli::render_error(
            &CliError::config_with_help(
                "No subcommand provided",
                "Run 'cuenv --help' for usage information",
            ),
            json_format,
        );
        return cuenv::cli::exit_code_for(&CliError::config("No subcommand provided"));
    };

    // Handle completions command
    if let cli::Commands::Completions { shell } = &cli_command {
        cli::generate_completions(*shell);
        return EXIT_OK;
    }

    // Convert CLI command to internal command
    let command: Command = cli_command
        .into_command(cli.environment.clone())
        .with_cue_diagnostics(cue_diagnostics);

    // Execute synchronously
    match sync_dispatch::execute_sync_command(command, json_format) {
        Ok(()) => EXIT_OK,
        Err(err) => {
            cuenv::cli::render_error(&err, json_format);
            cuenv::cli::exit_code_for(&err)
        }
    }
}

pub fn warn_for_schema_cli_mismatch(command: &Command) -> Result<(), CliError> {
    if !should_precheck_schema_cli_mismatch(command) {
        return Ok(());
    }

    let Some(path) = cue_module_command_path(command) else {
        return Ok(());
    };
    commands::schema_compat::warn_for_path(path).map_err(CliError::from)
}

fn should_precheck_schema_cli_mismatch(command: &Command) -> bool {
    matches!(command, Command::Info { .. } | Command::Audit { .. })
}

fn cue_module_command_path(command: &Command) -> Option<&str> {
    match command {
        Command::Info { path, .. } | Command::Audit { path, .. } => path.as_deref().or(Some(".")),
        Command::Query(request) => Some(request.path.as_str()),
        Command::Version { .. }
        | Command::EnvRecover { .. }
        | Command::EnvPrint { .. }
        | Command::EnvList { .. }
        | Command::EnvLoad { .. }
        | Command::EnvStatus { .. }
        | Command::EnvCheck { .. }
        | Command::EnvInspect { .. }
        | Command::Allow { .. }
        | Command::Deny { .. }
        | Command::Export { .. }
        | Command::Exec { .. }
        | Command::Task { .. }
        | Command::Sync { .. }
        | Command::Fmt { .. }
        | Command::MigrateEnv { .. }
        | Command::Build { .. }
        | Command::Up { .. }
        | Command::Down { .. }
        | Command::Logs { .. }
        | Command::Ps { .. }
        | Command::Restart { .. }
        | Command::Infrastructure { .. }
        | Command::InfrastructureProvider { .. }
        | Command::Ci { .. }
        | Command::ShellInit { .. }
        | Command::ShellSession { .. }
        | Command::ShellRefresh
        | Command::Completions { .. }
        | Command::ChangesetAdd { .. }
        | Command::ChangesetStatus { .. }
        | Command::ChangesetFromCommits { .. }
        | Command::ReleasePrepare { .. }
        | Command::ReleaseVersion { .. }
        | Command::ReleasePublish { .. }
        | Command::ReleaseBinaries { .. }
        | Command::ReleaseVerify { .. }
        | Command::ReleaseCheck { .. }
        | Command::ReleaseCue { .. }
        | Command::ReleaseHomebrew { .. }
        | Command::SecretsSetup { .. }
        | Command::RuntimeOciActivate
        | Command::ToolsDownload
        | Command::ToolsActivate
        | Command::ToolsList
        | Command::CacheStatus { .. }
        | Command::CacheStats { .. }
        | Command::CacheVerify { .. }
        | Command::CacheGc { .. }
        | Command::CachePrune { .. }
        | Command::CacheInspect { .. }
        | Command::CacheDiff { .. } => None,
    }
}

/// Main CLI runner that handles errors properly and returns exit codes
#[instrument(name = "cuenv_run")]
async fn run(policy: RunPolicy, events: Option<TaskEvents>) -> i32 {
    let result = match policy.interrupts {
        InterruptPolicy::Command => Box::pin(real_main(events)).await,
        // Use biased select to prefer signal handling over normal completion
        // This ensures cleanup runs even if the child process exits simultaneously
        InterruptPolicy::Process => {
            let main = real_main(events);
            tokio::pin!(main);
            tokio::select! {
                biased;

                () = stop_requested() => {
                    // A run with cleanups to do is asked to stop, not ended:
                    // it stops its tasks and runs the cleanups that are due.
                    // A second interrupt ends the process as an interrupt
                    // always has.
                    if cuenv_task_exec::interrupt::request_all() > 0 {
                        tokio::select! {
                            biased;
                            () = stop_requested() => {}
                            _ = &mut main => {}
                        }
                    }
                    // Terminate all child processes gracefully before exiting
                    let registry = cuenv_task_exec::global_registry();
                    registry.terminate_all(std::time::Duration::from_secs(5)).await;

                    // Output the renderer holds until its task ends is printed
                    // now: an interrupted run must not lose it.
                    cuenv_events::emit_shutdown!();
                    cuenv_events::wait_for_cli_renderer(std::time::Duration::from_secs(2)).await;

                    // Clean up terminal state to prevent escape sequence garbage
                    cleanup_terminal();
                    return EXIT_INTERRUPTED;
                }
                result = &mut main => result,
            }
        }
    };
    match result {
        Ok(()) => EXIT_OK,
        Err(err) => {
            cuenv::cli::render_error(&err, policy.errors);
            cuenv::cli::exit_code_for(&err)
        }
    }
}

/// Resolves when the process is asked to stop: Ctrl-C everywhere, and on Unix
/// also SIGTERM (a supervisor or `kill`) and SIGHUP (the terminal closed).
///
/// Tasks run in process groups of their own, so a signal that kills cuenv
/// outright leaves their processes behind. Handling every stop request the
/// same way lets the interrupt path terminate them first.
async fn stop_requested() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        match (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            (Ok(mut terminate), Ok(mut hang_up)) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                    _ = hang_up.recv() => {}
                }
                return;
            }
            (terminate, hang_up) => {
                ::tracing::warn!(
                    terminate_error = ?terminate.err(),
                    hang_up_error = ?hang_up.err(),
                    "cannot install the SIGTERM and SIGHUP handlers; only Ctrl-C stops tasks cleanly"
                );
            }
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Clean up terminal state on interrupt.
/// This prevents escape sequence garbage from being printed when the user
/// presses Ctrl-C while terminal queries are in-flight.
fn cleanup_terminal() {
    use std::io::Write;

    let mut stdout = std::io::stdout();

    // Disable raw mode if it was enabled (e.g., by TUI)
    let _ = crossterm::terminal::disable_raw_mode();

    // Pop keyboard enhancement flags (kitty protocol) if enabled
    let _ = stdout.execute(crossterm::event::PopKeyboardEnhancementFlags);

    // Show cursor if it was hidden
    let _ = stdout.execute(crossterm::cursor::Show);

    // Leave alternate screen if we were in it
    let _ = stdout.execute(crossterm::terminal::LeaveAlternateScreen);

    // Flush to ensure all escape sequences are sent
    let _ = stdout.flush();

    // Drain any pending input from stdin to consume terminal responses
    // that might have been sent by child processes or terminal queries
    drain_stdin();
}

/// Drain pending input from stdin without blocking.
/// This consumes any terminal responses that are waiting in the input buffer.
fn drain_stdin() {
    use std::time::Duration;

    // Wait briefly for any in-flight terminal responses to arrive
    std::thread::sleep(Duration::from_millis(50));

    // Poll for events with short timeout to drain any pending input
    // This uses crossterm's event system which handles the non-blocking read safely
    while crossterm::event::poll(Duration::from_millis(10)).unwrap_or(false) {
        // Read and discard the event
        let _ = crossterm::event::read();
    }
}

/// Real main implementation that can return `CliError`
#[instrument(name = "cuenv_real_main")]
async fn real_main(events: Option<TaskEvents>) -> Result<(), CliError> {
    // Handle shell completion requests first (before any other processing)
    // The shell calls us with special env vars to request completions
    if cli::try_complete() {
        return Ok(());
    }

    // Check if we're being called as a supervisor process
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() > 1 && args[1] == "__hook-supervisor" {
        return hook_supervisor::run_hook_supervisor(args).await;
    }

    // Parse CLI arguments and initialize event system
    let init_result = match initialize_cli_and_tracing().await {
        Ok(result) => result,
        Err(e) => {
            return Err(CliError::config_with_help(
                format!("Failed to parse CLI arguments: {e}"),
                "Check your command line arguments and try again",
            ));
        }
    };

    // Handle --llms flag (print LLM context and exit)
    if init_result.cli.llms {
        cuenv_events::print_redacted(LLMS_CONTENT);
        return Ok(());
    }

    // Ensure a subcommand was provided
    let cue_diagnostics = init_result.cli.cue_diagnostics();
    let Some(cli_command) = init_result.cli.command else {
        return Err(CliError::config_with_help(
            "No subcommand provided",
            "Run 'cuenv --help' for usage information",
        ));
    };

    // Handle completions command specially (before converting to internal command)
    if let cli::Commands::Completions { shell } = &cli_command {
        cli::generate_completions(*shell);
        return Ok(());
    }

    let forwarder = events
        .zip(tracing::subscribe_global_events())
        .map(|(events, receiver)| tokio::spawn(events.forward(receiver)));

    // Create executor with the command's package for correct module caching.
    // Each command specifies its package (--package flag, defaults to "cuenv"),
    // and the executor caches the module evaluation for that specific package.
    let executor = create_executor(cli_command.package());

    // Convert CLI command to internal command, passing global environment
    let command: Command = cli_command
        .into_command(init_result.cli.environment.clone())
        .with_cue_diagnostics(cue_diagnostics);

    // Execute the command with the shared executor for module caching
    let json_format = if init_result.cli.json {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    };
    // The command future holds every command's state, and grows with the
    // manifest types the commands carry; it is built once per process.
    let result = Box::pin(async_dispatch::execute_command_safe(
        command,
        json_format,
        &executor,
    ))
    .await;

    // The command's output is printed and its verdict is decided. If it used
    // the cache and a size or age limit is set, trim the cache now, within a
    // few seconds. Nothing in here can change either.
    cuenv_task_exec::cache_budget::run_noted().await;

    // Signal renderers to finish processing and exit gracefully
    cuenv_events::emit_shutdown!();

    // Wait for the renderer and the launcher's events to catch up
    for handle in init_result.renderer_handle.into_iter().chain(forwarder) {
        // Give each time to process final events, then abort if stuck
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    }

    // Shut down the global event bus BEFORE the tokio runtime exits.
    // This closes the mpsc channel that the forwarding task waits on,
    // allowing the task to exit and preventing a runtime shutdown deadlock.
    tracing::shutdown_global_events();
    tracing::shutdown_telemetry();

    result
}

/// Result of CLI and tracing initialization
struct InitResult {
    cli: cli::Cli,
    /// Handle to the renderer task (if running).
    /// This handle should be awaited before program exit to ensure
    /// all events are properly rendered.
    renderer_handle: Option<tokio::task::JoinHandle<()>>,
}

/// Create a [`CommandExecutor`] with the given package name.
///
/// The executor provides centralized module evaluation - commands that need
/// CUE access can call `executor.module()` to get the cached evaluation.
pub fn create_executor(package: &str) -> Arc<CommandExecutor> {
    Arc::new(CommandExecutor::new(package.to_string()))
}

/// Initialize CLI parsing and tracing configuration
#[instrument(name = "cuenv_initialize_cli_and_tracing")]
async fn initialize_cli_and_tracing() -> Result<InitResult, CliError> {
    // Parse CLI arguments once
    let cli = cli::parse();

    // Derive tracing configuration from parsed CLI
    // In normal mode, use Pretty which suppresses output unless DEBUG level
    // Dev format is verbose and always outputs - only use when explicitly requested
    let trace_format = if cli.json {
        TracingFormat::Json
    } else {
        TracingFormat::Pretty
    };

    let log_level = match cli.level {
        tracing::LogLevel::Trace => Level::TRACE,
        tracing::LogLevel::Debug => Level::DEBUG,
        tracing::LogLevel::Info => Level::INFO,
        tracing::LogLevel::Warn => Level::WARN,
        tracing::LogLevel::Error => Level::ERROR,
    };

    // Initialize enhanced tracing with event capture
    let tracing_config = TracingConfig {
        format: trace_format,
        level: log_level,
        ..Default::default()
    };

    // Initialize tracing and get the event receiver for the main renderer
    let receiver = match tracing::init_tracing_with_events(tracing_config) {
        Ok(rx) => rx,
        Err(e) => {
            return Err(CliError::config(format!(
                "Failed to initialize tracing: {e}"
            )));
        }
    };

    // Check if TUI mode is enabled (Task command with --tui flag)
    let tui_mode = matches!(&cli.command, Some(cli::Commands::Task { tui: true, .. }));

    // Spawn appropriate renderer based on output mode
    // Skip CLI renderer in TUI mode - TUI handles its own event rendering
    let renderer_handle = if cli.json {
        // JSON mode: output structured JSON events
        let renderer = JsonRenderer::new();
        Some(match json_event_stream(&cli) {
            JsonEventStream::StandardOutput => tokio::spawn(async move {
                renderer.run(receiver).await;
            }),
            JsonEventStream::StandardError => {
                tokio::spawn(render_json_events_to_standard_error(renderer, receiver))
            }
        })
    } else if tui_mode {
        // TUI mode: don't spawn CLI renderer, TUI subscribes to events directly
        // Drop the receiver to avoid memory buildup
        drop(receiver);
        None
    } else {
        // CLI mode: pretty-print events to terminal. Only here do tasks
        // choose how their output is printed.
        cuenv_events::enable_output_styles();
        if let Some(style) = requested_output_style(&cli) {
            cuenv_events::force_output_style(style);
        }
        let renderer = CliRenderer::new();
        Some(tokio::spawn(async move {
            renderer.run(receiver).await;
        }))
    };

    Ok(InitResult {
        cli,
        renderer_handle,
    })
}

/// The `--output-style` of the command, if it has the flag and it was given.
const fn requested_output_style(cli: &cli::Cli) -> Option<cuenv_events::OutputStyle> {
    match &cli.command {
        Some(cli::Commands::Task { output_style, .. }) => *output_style,
        Some(cli::Commands::Ci(args)) => args.output_style,
        _ => None,
    }
}

/// Where JSON events go in `--json` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonEventStream {
    /// Interleaved with the result on standard output.
    StandardOutput,
    /// Standard error, for commands whose standard output is exactly one
    /// JSON envelope (`cuenv infrastructure`).
    StandardError,
}

const fn json_event_stream(cli: &cli::Cli) -> JsonEventStream {
    match &cli.command {
        Some(cli::Commands::Infrastructure { .. }) => JsonEventStream::StandardError,
        _ => JsonEventStream::StandardOutput,
    }
}

/// Render JSON events to standard error until the shutdown event.
async fn render_json_events_to_standard_error(
    renderer: JsonRenderer,
    mut receiver: cuenv_events::EventReceiver,
) {
    while let Some(event) = receiver.recv().await {
        if let Err(error) = renderer.render_to_writer(&event, std::io::stderr().lock()) {
            ::tracing::debug!(%error, "failed to write JSON event");
        }
        if matches!(
            event.category,
            cuenv_events::EventCategory::System(cuenv_events::SystemEvent::Shutdown)
        ) {
            break;
        }
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
