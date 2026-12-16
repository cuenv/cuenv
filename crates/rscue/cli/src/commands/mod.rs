//! Subcommand modules and cold-boundary [`CliCommand`] dispatch.

pub mod eval;
pub mod export;
pub mod login;
mod mod_common;
pub mod mod_edit;
pub mod mod_fix;
pub mod mod_get;
pub mod mod_init;
pub mod mod_mirror;
pub mod mod_publish;
pub mod mod_resolve;
pub mod mod_tidy;
mod module_root;
mod render;
pub mod version;
pub mod vet;

pub use eval::EvalCommand;
pub use export::ExportCommand;
pub use login::LoginCommand;
pub use mod_edit::ModEditCommand;
pub use mod_fix::ModFixCommand;
pub use mod_get::ModGetCommand;
pub use mod_init::ModInitCommand;
pub use mod_mirror::ModMirrorCommand;
pub use mod_publish::ModPublishCommand;
pub use mod_resolve::ModResolveCommand;
pub use mod_tidy::ModTidyCommand;
pub use version::VersionCommand;
pub use vet::VetCommand;

use crate::args::{Cli, Command, ModCommand};
use crate::diag::AllErrors;
use crate::traits::CliCommand;

/// Converts parsed [`Cli`] into a boxed [`CliCommand`] trait object.
#[must_use]
pub fn build_command(cli: Cli) -> Box<dyn CliCommand> {
    let all_errors = cli.all_errors;
    match cli.command {
        Command::Eval(args) => Box::new(EvalCommand::new(
            args,
            if all_errors {
                AllErrors::Yes
            } else {
                AllErrors::No
            },
        )),
        Command::Export(args) => Box::new(ExportCommand::new(
            args,
            if all_errors {
                AllErrors::Yes
            } else {
                AllErrors::No
            },
        )),
        Command::Vet(args) => Box::new(VetCommand::new(
            args,
            if all_errors {
                AllErrors::Yes
            } else {
                AllErrors::No
            },
        )),
        Command::Version(_) => Box::new(VersionCommand),
        Command::Login(args) => Box::new(LoginCommand::new(args)),
        Command::Mod(args) => match args.command {
            ModCommand::Edit(args) => Box::new(ModEditCommand::new(args)),
            ModCommand::Fix => Box::new(ModFixCommand),
            ModCommand::Get(args) => Box::new(ModGetCommand::new(args)),
            ModCommand::Init(args) => Box::new(ModInitCommand::new(args)),
            ModCommand::Mirror(args) => Box::new(ModMirrorCommand::new(args)),
            ModCommand::Publish(args) => Box::new(ModPublishCommand::new(args)),
            ModCommand::Resolve(args) => Box::new(ModResolveCommand::new(args)),
            ModCommand::Tidy(args) => Box::new(ModTidyCommand::new(args)),
        },
    }
}
