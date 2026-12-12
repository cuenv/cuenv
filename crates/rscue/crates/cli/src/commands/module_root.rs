//! Finding and reading the current module, as Go `cue`'s `mod` subcommands do.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rscue_loader::{CueModFileParser, ModFileParser, ModuleFile};

use crate::error::CliError;

/// The nearest directory at or above `dir` holding `cue.mod` (Go `findModuleRoot`).
pub fn find_module_root(dir: &Path) -> Result<PathBuf, CliError> {
    if inside_cue_mod(dir) {
        return Err(CliError::Plain(
            "cannot run this command inside the cue.mod directory".into(),
        ));
    }
    dir.ancestors()
        .find(|dir| dir.join("cue.mod").exists())
        .map(Path::to_path_buf)
        .ok_or_else(|| CliError::Plain("module root not found".into()))
}

/// Reads `cue.mod/module.cue` of the module enclosing `dir` (Go `readModuleFile`), returning
/// the module root and the file.
pub fn read_module_file(dir: &Path) -> Result<(PathBuf, ModuleFile), CliError> {
    let root = find_module_root(dir)?;
    let path = root.join("cue.mod/module.cue");
    let source = std::fs::read_to_string(&path)
        .map_err(|e| CliError::Plain(format!("open {}: {e}", path.display())))?;
    let file = CueModFileParser.parse_mod_file(&path, &source)?;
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
