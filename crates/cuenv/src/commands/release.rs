//! Release management CLI commands.
//!
//! This module provides CLI commands for:
//! - `cuenv changeset add` - Create a new changeset
//! - `cuenv changeset status` - View pending changesets
//! - `cuenv changeset from-commits` - Generate changeset from conventional commits
//! - `cuenv release version` - Calculate and apply version bumps
//! - `cuenv release publish` - Publish workspace packages to crates.io in dependency order
//! - `cuenv release binaries` - Build, package and publish binary releases
//! - `cuenv release check` - Verify a commit is ready to be tagged
//! - `cuenv release cue` - Publish the project's CUE module to the registry
//! - `cuenv release homebrew` - Publish the Homebrew formula for uploaded release binaries

mod binaries;
mod check;
mod cue;
mod homebrew;
mod implementation;
mod lockstep;
mod prepare;
mod stability;
mod verify;

pub use binaries::{ReleaseBinariesOptions, ReleaseBinariesPhase, execute_release_binaries};
pub use check::{CiCheck, ReleaseCheckOptions, ReleaseCheckReport, execute_release_check};
pub use cue::{ReleaseCueOptions, execute_release_cue};
pub use homebrew::{ReleaseHomebrewOptions, execute_release_homebrew};
#[cfg(test)]
pub use implementation::execute_changeset_status;
pub use implementation::{
    ChangesetDescription, ChangesetStatusOutput, ChangesetSummary, OutputFormat,
    PackageBumpSummary, execute_changeset_add, execute_changeset_from_commits,
    execute_changeset_status_with_format, execute_release_publish, execute_release_version,
};
pub use prepare::{PackageBumpInfo, ReleasePrepareOptions, execute_release_prepare};
pub use verify::execute_release_verify;
