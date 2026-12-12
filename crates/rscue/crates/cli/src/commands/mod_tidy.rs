//! `rscue mod tidy`: resolves and writes the published and local module files.

use std::cell::OnceCell;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use rscue_loader::modload::{self, CacheRegistry, Registry, TidyError, TidyOptions};
use rscue_loader::module::Version;
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CueRegistryConfig, ModuleFile, UreqOciRegistryClient,
};

use super::module_root::find_module_root;
use crate::args::ModTidyArgs;
use crate::error::{CliError, plain_message};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod tidy [--check] [--local-only]`.
#[derive(Clone, Debug)]
pub struct ModTidyCommand {
    args: ModTidyArgs,
}

impl ModTidyCommand {
    pub fn new(args: ModTidyArgs) -> Self {
        Self { args }
    }
}

impl CliCommand for ModTidyCommand {
    fn name(&self) -> &'static str {
        "mod tidy"
    }

    /// Go `runModTidy`.
    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let check = parse_bool_flag("--check", self.args.check.as_deref())?;
        let options = TidyOptions {
            local_only: parse_bool_flag("--local-only", self.args.local_only.as_deref())?,
        };
        if !self.args.args.is_empty() {
            return Err(CliError::Plain(format!(
                "accepts 0 arg(s), received {}",
                self.args.args.len()
            )));
        }
        let root = find_module_root(&ctx.work_dir)?;
        let registry = LazyRegistry::default();
        if check {
            modload::check_tidy(&root, &registry, Some(&options)).map_err(suggest_mod_command)?;
            return Ok(0);
        }

        let result =
            modload::tidy(&root, &registry, Some(&options)).map_err(suggest_mod_command)?;
        let module_path = root.join("cue.mod/module.cue");
        if let Some(module) = &result.module {
            let data = module.format();
            CueModFileParser
                .parse_non_strict(Path::new("-"), &data)
                .map_err(|error| invalid_generated_file(&module_path, error))?;
            write_module_file(&module_path, &data)?;
        }
        let local_path = root.join("cue.mod/local-module.cue");
        if let Some(local) = &result.local {
            let base = match result.module {
                Some(module) => module,
                None => {
                    let source = fs::read_to_string(&module_path)
                        .map_err(|error| path_error("open", &module_path, error))?;
                    CueModFileParser
                        .parse_non_strict(Path::new("cue.mod/module.cue"), &source)
                        .map_err(|error| CliError::Plain(error.to_string()))?
                }
            };
            let data = local
                .format_local(&base)
                .map_err(|error| invalid_generated_file(&local_path, error))?;
            write_module_file(&local_path, &data)?;
        } else {
            remove_local_file(&local_path)?;
        }
        Ok(0)
    }
}

/// Boolean spelling accepted by Go's pflag.
fn parse_bool_flag(flag: &str, value: Option<&str>) -> Result<bool, CliError> {
    match value {
        Some("1" | "t" | "T" | "true" | "TRUE" | "True") => Ok(true),
        Some("0" | "f" | "F" | "false" | "FALSE" | "False") | None => Ok(false),
        Some(value) => Err(CliError::Plain(format!(
            "invalid argument {value:?} for {flag:?} flag: must be true or false"
        ))),
    }
}

/// Converts Clap's unknown-option diagnostic for the tidy command to Go's wording.
pub(crate) fn unknown_flag(error: &clap::Error) -> Option<String> {
    use clap::error::{ContextKind, ErrorKind};

    if error.kind() != ErrorKind::UnknownArgument
        || !error
            .get(ContextKind::Usage)?
            .to_string()
            .contains("mod tidy [")
    {
        return None;
    }
    let flag = error.get(ContextKind::InvalidArg)?.to_string();
    if flag.starts_with("--") {
        let name = flag.split('=').next()?;
        Some(format!("unknown flag: {name}"))
    } else {
        let name = flag.strip_prefix('-')?.chars().next()?;
        Some(format!("unknown shorthand flag: {name:?} in {flag}"))
    }
}

/// Go `suggestModCommand`.
fn suggest_mod_command(error: TidyError) -> CliError {
    CliError::Plain(match error {
        TidyError::NoLanguageVersion(message) => format!("{message}; run 'cue mod fix'"),
        TidyError::NotTidy(reason) if reason.is_empty() => {
            "module is not tidy, use 'cue mod tidy'".into()
        }
        TidyError::NotTidy(reason) => format!("module is not tidy, use 'cue mod tidy': {reason}"),
        TidyError::Other(message) | TidyError::RegistryModule(message) => message,
    })
}

fn invalid_generated_file(path: &Path, error: TidyError) -> CliError {
    CliError::Plain(format!(
        "internal error: invalid module file generated for {}: {error}",
        path.display()
    ))
}

/// Go `writeModuleFile` and `writeFileIfChanged`, preserving mtime on a no-op.
fn write_module_file(path: &Path, data: &str) -> Result<(), CliError> {
    match fs::read(path) {
        Ok(old) if old == data.as_bytes() => return Ok(()),
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(path_error("open", path, error));
        }
        _ => {}
    }
    let mut file = File::create(path).map_err(|error| path_error("open", path, error))?;
    file.write_all(data.as_bytes())
        .map_err(|error| path_error("write", path, error))
}

/// Go `os.Remove` removes a file or empty directory.
fn remove_local_file(path: &Path) -> Result<(), CliError> {
    let result = if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(path_error("remove", path, error)),
    }
}

fn path_error(operation: &str, path: &Path, error: io::Error) -> CliError {
    let message = error.to_string();
    let message = message
        .split_once(" (os error ")
        .map_or(&*message, |(message, _)| message);
    let mut message = message.to_owned();
    if let Some(first) = message.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    CliError::Plain(format!("{operation} {}: {message}", path.display()))
}

/// Go `getLazyRegistry` and `modconfig.LazyRegistry`, initialized on its first use.
#[derive(Default)]
struct LazyRegistry {
    inner: OnceCell<Result<CacheRegistry<UreqOciRegistryClient>, String>>,
}

impl LazyRegistry {
    fn registry(&self) -> Result<&CacheRegistry<UreqOciRegistryClient>, TidyError> {
        self.inner
            .get_or_init(|| {
                let config = CueRegistryConfig::from_env().map_err(|error| {
                    format!("bad value for registry: {}", plain_message(error))
                })?;
                let cache = CueCacheLayout::discover_from_env().ok_or_else(|| {
                    let reason = if cfg!(any(target_os = "macos", target_os = "ios")) {
                        "$HOME is not defined"
                    } else {
                        "neither $XDG_CACHE_HOME nor $HOME are defined"
                    };
                    format!(
                        "cannot determine system cache directory (consider setting $CUE_CACHE_DIR): {reason}"
                    )
                })?;
                Ok(CacheRegistry::new(UreqOciRegistryClient::new(config), cache))
            })
            .as_ref()
            .map_err(|message| TidyError::Other(message.clone()))
    }
}

impl Registry for LazyRegistry {
    fn fetch(&self, module: &Version) -> Result<PathBuf, TidyError> {
        self.registry()?.fetch(module)
    }

    fn mod_file(&self, module: &Version) -> Result<ModuleFile, TidyError> {
        self.registry()?.mod_file(module)
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        self.registry()?.module_versions(path)
    }
}
