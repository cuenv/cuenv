//! Shared registry setup, diagnostics, and file writes for module commands.

use std::borrow::Cow;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use rscue_core::{FileSystem, OsFileSystem, VfsErrorKind};
use rscue_loader::modload::{CacheRegistry, TidyError};
use rscue_loader::{CueCacheLayout, CueRegistryConfig, LoaderError, ModFileParser, UreqOciRegistryClient};

use crate::error::{CliError, path_error, plain_message, read_path_error};

pub(super) fn plain(error: impl ToString) -> CliError {
    CliError::Plain(error.to_string())
}

pub(super) fn registry_config_error(error: LoaderError) -> CliError {
    match error {
        LoaderError::RegistryConfigFile(error) => read_path_error(&error.path.clone(), error),
        error => plain(format!("bad value for registry: {}", plain_message(error))),
    }
}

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

/// Reads a file that may not exist.
pub(super) fn read_optional(fs: &OsFileSystem, path: &Path) -> Result<Option<Vec<u8>>, CliError> {
    match fs.read_bytes(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind == VfsErrorKind::NotFound => Ok(None),
        Err(error) => Err(read_path_error(path, error)),
    }
}

/// Go `os.Remove` of `local-module.cue`, which also removes an empty directory;
/// a missing file is not an error.
pub(super) fn remove_local_file(fs: &OsFileSystem, path: &Path) -> Result<(), CliError> {
    let result = if fs.is_dir_no_follow(path) {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(path_error("remove", path, error)),
    }
}

/// Decodes a module file using Go's BOM-aware CUE text decoder.
pub(super) fn module_file_source(bytes: &[u8]) -> Cow<'_, str> {
    let from_bytes = match bytes {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => return String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)),
    };
    let (chunks, remainder) = bytes[2..].as_chunks::<2>();
    let trailing = (!remainder.is_empty()).then_some(0xfffd);
    let units = chunks.iter().copied().map(from_bytes);
    Cow::Owned(
        char::decode_utf16(units.chain(trailing))
            .map(|rune| rune.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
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
