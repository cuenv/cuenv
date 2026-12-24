//! CLI entry point and shell completion handling.

use super::Commands;
use clap::{CommandFactory, Parser};
use clap_complete::Shell;

/// Main CLI entry point for cuenv.
///
/// A modern application build toolchain with typed environments and CUE-powered task orchestration.
#[derive(Parser, Debug)]
#[command(name = "cuenv")]
#[command(
    about = "A modern application build toolchain with typed environments and CUE-powered task orchestration"
)]
#[command(long_about = None)]
#[command(version)]
pub struct Cli {
    /// The subcommand to execute.
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Logging verbosity level.
    #[arg(
        short = 'L',
        long,
        global = true,
        help = "Set logging level",
        default_value = "warn",
        value_enum
    )]
    pub level: crate::tracing::LogLevel,

    /// Emit JSON envelope regardless of format.
    #[arg(long, global = true, help = "Emit JSON envelope regardless of format")]
    pub json: bool,

    /// Environment-specific overrides (e.g., development, production).
    #[arg(
        long = "env",
        short = 'e',
        global = true,
        help = "Select a declared environment: the value of each scoped variable under its name (e.g., production)"
    )]
    pub environment: Option<String>,

    /// Print CUE errors that infrastructure commands withhold.
    #[arg(
        long,
        global = true,
        help = "Print the CUE errors infrastructure commands withhold because they can hold private configuration values"
    )]
    pub show_diagnostics: bool,

    /// Print LLM context information (llms.txt).
    #[arg(long, global = true, help = "Print LLM context information (llms.txt)")]
    pub llms: bool,
}

impl Cli {
    /// Whether infrastructure commands print the CUE errors they withhold.
    #[must_use]
    pub const fn cue_diagnostics(&self) -> crate::commands::infrastructure::CueDiagnostics {
        if self.show_diagnostics {
            crate::commands::infrastructure::CueDiagnostics::Shown
        } else {
            crate::commands::infrastructure::CueDiagnostics::Withheld
        }
    }
}

/// Generate shell completions using `clap_complete`'s dynamic completion system
///
/// The binary itself handles completion requests via environment variables.
/// This function outputs instructions for the user to set up completions.
pub fn generate_completions(shell: Shell) {
    let shell_name = match shell {
        Shell::Bash => "bash",
        Shell::Fish => "fish",
        Shell::Zsh => "zsh",
        Shell::Elvish => "elvish",
        Shell::PowerShell => "powershell",
        _ => "unknown",
    };

    // Print instructions for the user
    cuenv_events::println_redacted(&format!("# cuenv shell completions for {shell_name}"));
    cuenv_events::println_redacted("#");
    cuenv_events::println_redacted("# Add the following to your shell config:");
    cuenv_events::println_redacted("");

    match shell {
        Shell::Bash => {
            cuenv_events::println_redacted(r"source <(COMPLETE=bash cuenv)");
        }
        Shell::Zsh => {
            cuenv_events::println_redacted(r"source <(COMPLETE=zsh cuenv)");
        }
        Shell::Fish => {
            cuenv_events::println_redacted(r"COMPLETE=fish cuenv | source");
        }
        Shell::Elvish => {
            cuenv_events::println_redacted(r"eval (E:COMPLETE=elvish cuenv | slurp)");
        }
        Shell::PowerShell => {
            cuenv_events::println_redacted(
                r#"$env:COMPLETE = "powershell"; cuenv | Out-String | Invoke-Expression; Remove-Item Env:\COMPLETE"#,
            );
        }
        _ => {
            cuenv_events::println_redacted("# Shell not supported for dynamic completions");
        }
    }
}

/// Try to handle a completion request. Returns true if this was a completion request.
///
/// Call this early in `main()` - if it returns true, exit immediately.
///
/// Only a request the completion library really answered counts. `COMPLETE`
/// set to nothing or to `0` is not a request, so the command the caller typed
/// runs as usual; a value naming no shell is refused with an error instead of
/// being taken for a handled request.
pub fn try_complete() -> bool {
    use clap_complete::env::CompleteEnv;

    let arguments = std::env::args_os();
    let current_dir = std::env::current_dir().ok();
    CompleteEnv::with_factory(Cli::command)
        .try_complete(arguments, current_dir.as_deref())
        .unwrap_or_else(|error| error.exit())
}

/// Parse command line arguments into a CLI structure.
#[must_use]
pub fn parse() -> Cli {
    Cli::parse()
}
