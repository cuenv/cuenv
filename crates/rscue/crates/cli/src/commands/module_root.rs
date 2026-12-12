//! Finding and reading the current module, as Go `cue`'s `mod` subcommands do.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rscue_loader::{CueModFileParser, ModuleFile};

use crate::error::{CliError, path_error, read_path_error};

/// The nearest directory at or above `dir` holding `cue.mod` (Go `findModuleRoot`).
pub fn find_module_root(dir: &Path) -> Result<PathBuf, CliError> {
    if inside_cue_mod(dir) {
        return Err(CliError::Plain(
            "cannot run this command inside the cue.mod directory".into(),
        ));
    }
    for dir in dir.ancestors() {
        let path = dir.join("cue.mod");
        match std::fs::metadata(&path) {
            Ok(_) => return Ok(dir.to_path_buf()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(path_error("stat", &path, error)),
        }
    }
    Err(CliError::Plain("module root not found".into()))
}

/// Reads `cue.mod/module.cue` of the module enclosing `dir` (Go `readModuleFile`), returning
/// the module root and the file.
pub fn read_module_file(dir: &Path) -> Result<(PathBuf, ModuleFile), CliError> {
    let root = find_module_root(dir)?;
    let path = root.join("cue.mod/module.cue");
    let source = std::fs::read_to_string(&path).map_err(|error| read_path_error(&path, error))?;
    let file = CueModFileParser
        .parse_non_strict(&path, &source)
        .map_err(|error| CliError::Plain(error.to_string()))?;
    Ok((root, file))
}

/// Whether `dir` lies within a `cue.mod` directory, other than in its `pkg`, `usr` or `gen`
/// trees (Go `modpkgload.InsideCueMod`).
fn inside_cue_mod(dir: &Path) -> bool {
    let parts: Vec<&OsStr> = dir.iter().collect();
    parts
        .iter()
        .rposition(|part| *part == "cue.mod")
        .is_some_and(|i| {
            !parts
                .get(i + 1)
                .is_some_and(|next| ["pkg", "usr", "gen"].iter().any(|tree| next == tree))
        })
}
