//! `rscue mod edit`: edits module metadata and local replacements.

use std::fs;
use std::io::ErrorKind;

use rscue_core::{FileSystem, OsFileSystem, VfsErrorKind};
use rscue_loader::modedit::{LocalChange, ModuleEdit, edit_local_module_file, edit_module_file};
use rscue_loader::{LOCAL_MODULE_FILE, MODULE_FILE};

use super::mod_common::{module_file_source, plain, write_file_if_changed};
use super::module_root::find_module_root;
use crate::args::ModEditArgs;
use crate::error::{CliError, path_error, read_path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod edit`.
#[derive(Clone, Debug)]
pub struct ModEditCommand {
    args: ModEditArgs,
}

impl ModEditCommand {
    pub fn new(args: ModEditArgs) -> Self {
        Self { args }
    }
}

impl CliCommand for ModEditCommand {
    fn name(&self) -> &'static str {
        "mod edit"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let fs = OsFileSystem;
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let path = root.join(MODULE_FILE);
        let old = fs
            .read_bytes(&path)
            .map_err(|error| read_path_error(&path, error))?;
        let (base, data) =
            edit_module_file(&root, &module_file_source(&old), &self.args.edits).map_err(plain)?;
        write_file_if_changed(&path, Some(&old), &data)?;

        if !self.args.edits.iter().any(ModuleEdit::is_local) {
            return Ok(0);
        }
        let local_path = root.join(LOCAL_MODULE_FILE);
        let old_local = match fs.read_bytes(&local_path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind == VfsErrorKind::NotFound => None,
            Err(error) => return Err(read_path_error(&local_path, error)),
        };
        let source = old_local.as_deref().map(module_file_source);
        let change = edit_local_module_file(&root, &base, source.as_deref(), &self.args.edits)
            .map_err(plain)?;
        match change {
            LocalChange::Unchanged => {}
            LocalChange::Write(data) => {
                write_file_if_changed(&local_path, old_local.as_deref(), &data)?;
            }
            LocalChange::Remove => match fs::remove_file(&local_path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(path_error("remove", &local_path, error)),
            },
        }
        Ok(0)
    }
}
