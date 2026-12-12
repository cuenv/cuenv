//! Finding and reading the current module, as Go `cue`'s `mod` subcommands do.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rscue_core::FileSystem;
use rscue_loader::{MODULE_FILE, ModFileParser, ModuleFile};

use crate::error::{CliError, read_path_error, vfs_path_error};

/// The nearest directory at or above `dir` holding `cue.mod` (Go `findModuleRoot`).
pub fn find_module_root(fs: &impl FileSystem, dir: &Path) -> Result<PathBuf, CliError> {
    if inside_cue_mod(dir) {
        return Err(CliError::Plain(
            "cannot run this command inside the cue.mod directory".into(),
        ));
    }
    for dir in dir.ancestors() {
        let path = dir.join("cue.mod");
        if fs
            .try_exists(&path)
            .map_err(|error| vfs_path_error("stat", &path, error))?
        {
            return Ok(dir.to_path_buf());
        }
    }
    Err(CliError::Plain("module root not found".into()))
}

/// Reads `cue.mod/module.cue` of the module enclosing `dir` (Go `readModuleFile`).
pub fn read_module_file(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    dir: &Path,
) -> Result<ModuleFile, CliError> {
    let path = find_module_root(fs, dir)?.join(MODULE_FILE);
    let source = fs
        .read_to_string(&path)
        .map_err(|error| read_path_error(&path, error))?;
    Ok(parser.parse_non_strict(&path, &source)?)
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
