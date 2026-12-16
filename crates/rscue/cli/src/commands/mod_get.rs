//! `rscue mod get`: updates and writes the published module file.

use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::modload::{UpdateVersionsArgs, update_versions};
use rscue_loader::{CueModFileParser, MODULE_FILE};

use super::mod_common::{new_registry, plain, suggest_mod_command, write_file_if_changed};
use super::module_root::find_module_root;
use crate::args::ModGetArgs;
use crate::error::{CliError, read_path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod get <module>[@version] ...`.
#[derive(Clone, Debug)]
pub struct ModGetCommand {
    args: ModGetArgs,
}

impl ModGetCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: ModGetArgs) -> Self {
        Self { args }
    }
}

impl CliCommand for ModGetCommand {
    fn name(&self) -> &'static str {
        "mod get"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let fs = OsFileSystem;
        let parser = CueModFileParser;
        let registry = new_registry(&parser).map_err(plain)?;
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let module = update_versions(UpdateVersionsArgs {
            fs: &fs,
            parser: &parser,
            root: &root,
            registry: &registry,
            queries: &self.args.args,
        })
        .map_err(suggest_mod_command)?;
        let data = module.format_checked().map_err(|error| {
            plain(format!(
                "internal error: invalid module.cue file generated: {}",
                error.summary()
            ))
        })?;
        let path = root.join(MODULE_FILE);
        let old = fs
            .read_bytes(&path)
            .map_err(|error| read_path_error(&path, error))?;
        write_file_if_changed(&path, Some(&old), &data)?;
        Ok(0)
    }
}
