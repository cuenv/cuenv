//! # cuenv-codegen
//!
//! Syncs the files declared in a project's `codegen` configuration to disk.
//!
//! The CLI evaluates CUE and deserializes it into a
//! [`CodegenConfig`](cuenv_manifest::manifest::CodegenConfig); this crate takes that
//! configuration and brings the project directory in line with it:
//!
//! - **managed** files are always rewritten to match the configuration,
//! - **scaffold** files are created once and then left to the user,
//! - JSON content is linted and re-indented according to the file's format,
//! - the `cuenv codegen` section of `.gitignore` is kept in step,
//! - `check` and `diff` modes report drift instead of writing anything.
//!
//! Running configured formatters over the written files is orchestration that
//! needs the project environment, so it stays in the `cuenv` CLI.
//!
//! ```no_run
//! use cuenv_codegen::{SyncOptions, SyncRequest, sync_files};
//! use cuenv_core::DryRun;
//! use cuenv_manifest::manifest::CodegenConfig;
//! use std::path::Path;
//!
//! # fn main() -> cuenv_core::Result<()> {
//! let config = CodegenConfig::default();
//! let result = sync_files(&SyncRequest {
//!     project_root: Path::new("."),
//!     project_name: "my-service",
//!     codegen_config: &config,
//!     options: SyncOptions {
//!         dry_run: DryRun::No,
//!         check: false,
//!         diff: false,
//!     },
//!     formatter: None,
//! })?;
//! assert!(result.drift_paths.is_empty());
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

mod content;
mod destination;
mod gitignore;
mod publish;
mod sync;

pub use sync::{ContentFormatter, SyncOptions, SyncRequest, SyncResult, sync_files};
