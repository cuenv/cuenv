//! `rscue mod edit`: edits module metadata and local replacements.

use rscue_core::{FileSystem, OsFileSystem, decode_source};
use rscue_loader::modedit::{
    EditLocalModuleFileArgs, LocalChange, ModuleEdit, edit_local_module_file, edit_module_file,
};
use rscue_loader::{LOCAL_MODULE_FILE, MODULE_FILE};

use super::mod_common::{plain, read_optional, remove_local_file, write_file_if_changed};
use super::module_root::find_module_root;
use crate::args::ModEditArgs;
use crate::error::{CliError, read_path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod edit`.
#[derive(Clone, Debug)]
pub struct ModEditCommand {
    args: ModEditArgs,
}

impl ModEditCommand {
    #[must_use]
    /// Creates a new instance.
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
            edit_module_file(&root, &decode_source(&old), &self.args.edits).map_err(plain)?;
        write_file_if_changed(&path, Some(&old), &data)?;

        if !self.args.edits.iter().any(ModuleEdit::is_local) {
            return Ok(0);
        }
        let local_path = root.join(LOCAL_MODULE_FILE);
        let old_local = read_optional(fs, &local_path)?;
        let source = old_local.as_deref().map(decode_source);
        let change = edit_local_module_file(EditLocalModuleFileArgs {
            module_root: &root,
            base: &base,
            local_source: source.as_deref(),
            edits: &self.args.edits,
        })
        .map_err(plain)?;
        match change {
            LocalChange::Write(data) => {
                write_file_if_changed(&local_path, old_local.as_deref(), &data)?;
            }
            // Go removes the file whenever no replacement remains, which also clears a
            // dangling symlink that read as missing.
            LocalChange::Unchanged | LocalChange::Remove => remove_local_file(fs, &local_path)?,
        }
        Ok(0)
    }
}
