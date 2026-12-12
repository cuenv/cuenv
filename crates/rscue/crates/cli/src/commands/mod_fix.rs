//! `rscue mod fix`: migrates or formats cue.mod/module.cue.

use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::MODULE_FILE;
use rscue_loader::modedit::fix_legacy;

use super::mod_common::{module_file_source, plain, write_file_if_changed};
use super::module_root::find_module_root;
use crate::error::{CliError, read_path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod fix`.
#[derive(Clone, Debug)]
pub struct ModFixCommand;

impl CliCommand for ModFixCommand {
    fn name(&self) -> &'static str {
        "mod fix"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let fs = OsFileSystem;
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let path = root.join(MODULE_FILE);
        let old = fs
            .read_bytes(&path)
            .map_err(|error| read_path_error(&path, error))?;
        let module = fix_legacy(&path, &module_file_source(&old)).map_err(plain)?;
        let data = module.format_checked().map_err(|error| {
            plain(format!(
                "internal error: invalid module.cue file generated: {}",
                error.summary()
            ))
        })?;
        write_file_if_changed(&path, Some(&old), &data)?;
        Ok(0)
    }
}
