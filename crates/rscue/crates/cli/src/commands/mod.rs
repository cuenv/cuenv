//! Subcommand modules and cold-boundary [`CliCommand`] dispatch.

pub mod eval;
pub mod export;
pub mod login;
mod render;
pub mod version;
pub mod vet;

pub use eval::EvalCommand;
pub use export::ExportCommand;
pub use login::LoginCommand;
pub use version::VersionCommand;
pub use vet::VetCommand;

use crate::args::{Cli, Command};
use crate::traits::CliCommand;

/// Converts parsed [`Cli`] into a boxed [`CliCommand`] trait object.
pub fn build_command(cli: Cli) -> Box<dyn CliCommand> {
    let all_errors = cli.all_errors;
    match cli.command {
        Command::Eval(args) => Box::new(EvalCommand::new(args, all_errors)),
        Command::Export(args) => Box::new(ExportCommand::new(args, all_errors)),
        Command::Vet(args) => Box::new(VetCommand::new(args, all_errors)),
        Command::Version(_) => Box::new(VersionCommand),
        Command::Login(args) => Box::new(LoginCommand::new(args)),
    }
}
