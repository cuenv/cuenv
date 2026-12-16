//! 1Password secret resolution through the `op` CLI.

mod cli;
mod resolver;

pub use resolver::{OnePasswordConfig, OnePasswordResolver};
