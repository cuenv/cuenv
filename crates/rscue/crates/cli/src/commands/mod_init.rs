//! `rscue mod init`: writes `cue.mod/module.cue` for a new module, like Go `cue mod init`.

use std::cmp::Ordering;

use rscue_loader::cueversion::{LANGUAGE_VERSION, check_language_version};
use rscue_loader::{LanguageConfig, ModuleFile, SourceConfig, module, semver};

use crate::args::ModInitArgs;
use crate::error::CliError;
use crate::traits::{CliCommand, CliContext};

/// The earliest language version whose module files may declare `source`.
const SOURCE_LANGUAGE_VERSION: &str = "v0.9.0-alpha.0";

/// Executes `rscue mod init [module] [--source KIND] [--language-version VERSION]`.
#[derive(Clone, Debug)]
pub struct ModInitCommand {
    args: ModInitArgs,
}

impl ModInitCommand {
    pub fn new(args: ModInitArgs) -> Self {
        Self { args }
    }

    fn module_path(&self) -> Result<&str, CliError> {
        match self.args.args.as_slice() {
            [] => Ok("cue.example"),
            [path] => {
                module::check_path(path).map_err(|e| CliError::Plain(e.to_string()))?;
                Ok(path)
            }
            _ => Err(CliError::Plain("too many arguments".into())),
        }
    }

    fn module_file(&self, module: &str) -> Result<ModuleFile, CliError> {
        let source = match self.args.source.as_str() {
            "" => None,
            kind @ ("git" | "self") => Some(SourceConfig { kind: kind.into() }),
            kind => {
                return Err(CliError::Plain(format!(
                    "unrecognized source kind {kind:?}"
                )));
            }
        };
        let version = match self.args.language_version.as_str() {
            "current" => LANGUAGE_VERSION,
            version => version,
        };
        let version = check_language_version(version).map_err(CliError::Plain)?;
        if source.is_some() && semver::compare(version, SOURCE_LANGUAGE_VERSION) == Ordering::Less {
            return Err(CliError::Plain(format!(
                "invalid module file: source: not allowed at this language version; need at least {SOURCE_LANGUAGE_VERSION}"
            )));
        }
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
        if cue_mod.exists() {
            return Err(CliError::Plain("cue.mod already exists".into()));
        }
        let file = self.module_file(module)?;
        std::fs::create_dir_all(&cue_mod).map_err(|e| CliError::Plain(e.to_string()))?;
        std::fs::write(cue_mod.join("module.cue"), file.format())
            .map_err(|e| CliError::Plain(e.to_string()))?;
        Ok(0)
    }
}
