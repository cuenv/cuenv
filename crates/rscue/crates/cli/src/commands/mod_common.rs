//! Shared registry setup, diagnostics, and file writes for module commands.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use rscue_core::OsFileSystem;
use rscue_loader::modload::{CacheRegistry, TidyError};
use rscue_loader::{CueCacheLayout, CueRegistryConfig, ModFileParser, UreqOciRegistryClient};

use crate::error::{CliError, path_error};

/// Go `suggestModCommand`.
pub(super) fn suggest_mod_command(error: TidyError) -> CliError {
    CliError::Plain(match error {
        TidyError::NotTidy(reason) if reason.is_empty() => {
            "module is not tidy, use 'cue mod tidy'".into()
        }
        TidyError::NotTidy(reason) => format!("module is not tidy, use 'cue mod tidy': {reason}"),
        error if error.is_no_language_version() => format!("{error}; run 'cue mod fix'"),
        error => error.to_string(),
    })
}

/// Go `writeFileIfChanged`, preserving mtime on a no-op.
pub(super) fn write_file_if_changed(
    path: &Path,
    old: Option<&[u8]>,
    data: &str,
) -> Result<(), CliError> {
    if old == Some(data.as_bytes()) {
        return Ok(());
    }
    let mut file = File::create(path).map_err(|error| path_error("open", path, error))?;
    file.write_all(data.as_bytes())
        .map_err(|error| path_error("write", path, error))
}

/// Go `getRegistry`, resolving the registry and cache configuration.
pub(super) fn new_registry<P: ModFileParser>(
    parser: P,
) -> Result<CacheRegistry<UreqOciRegistryClient, P>, TidyError> {
    let config = CueRegistryConfig::from_env().map_err(TidyError::RegistryConfig)?;
    registry_with_config(parser, config)
}

pub(super) fn registry_with_config<P: ModFileParser>(
    parser: P,
    config: CueRegistryConfig,
) -> Result<CacheRegistry<UreqOciRegistryClient, P>, TidyError> {
    let cache = CueCacheLayout::from_env()?;
    cache.validate_root(&OsFileSystem)?;
    Ok(CacheRegistry::new(
        UreqOciRegistryClient::new(config),
        cache,
        parser,
    ))
}
