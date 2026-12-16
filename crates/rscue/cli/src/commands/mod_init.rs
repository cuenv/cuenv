//! `rscue mod init`: writes `cue.mod/module.cue` for a new module, like Go `cue mod init`.

use std::io::ErrorKind;

use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::cueversion::{LANGUAGE_VERSION, check_language_version};
use rscue_loader::{LanguageConfig, ModuleFile, SourceConfig, module};

use super::mod_common::plain;
use crate::args::ModInitArgs;
use crate::error::{CliError, path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod init [module] [--source KIND] [--language-version VERSION]`.
#[derive(Clone, Debug)]
pub struct ModInitCommand {
    args: ModInitArgs,
}

impl ModInitCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: ModInitArgs) -> Self {
        Self { args }
    }

    fn module_path(&self) -> Result<&str, CliError> {
        match self.args.args.as_slice() {
            [] => Ok("cue.example"),
            [path] => {
                module::check_path(path).map_err(plain)?;
                Ok(path)
            }
            _ => Err(plain("too many arguments")),
        }
    }

    fn module_file(&self, module: &str) -> Result<ModuleFile, CliError> {
        let source = match self.args.source.as_str() {
            "" => None,
            kind => Some(SourceConfig {
                kind: kind.parse().map_err(plain)?,
            }),
        };
        let version = match self.args.language_version.as_str() {
            "current" => LANGUAGE_VERSION,
            version => version,
        };
        let version = check_language_version(version).map_err(plain)?;
        let (base_module, major, _) = module::split_package_version(module);
        Ok(ModuleFile {
            module: module.into(),
            base_module: base_module.into(),
            major_version: (!major.is_empty()).then(|| major.into()),
            language: Some(LanguageConfig {
                version: version.into(),
            }),
            source,
            ..ModuleFile::default()
        })
    }
}

impl CliCommand for ModInitCommand {
    fn name(&self) -> &'static str {
        "mod init"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        // Go's order: the module path, then an existing `cue.mod`, then the flags.
        let module = self.module_path()?;
        let cue_mod = ctx.work_dir.join("cue.mod");
        if OsFileSystem.exists(&cue_mod) {
            return Err(plain("cue.mod already exists"));
        }
        let data = self.module_file(module)?.format_checked()?;
        match std::fs::create_dir(&cue_mod) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(path_error("mkdir", &cue_mod, error)),
        }
        let path = cue_mod.join("module.cue");
        std::fs::write(&path, data).map_err(|error| path_error("open", &path, error))?;
        Ok(0)
    }
}
