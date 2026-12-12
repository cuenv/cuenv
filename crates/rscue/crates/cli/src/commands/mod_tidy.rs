//! `rscue mod tidy`: resolves and writes the published and local module files.

use std::cell::OnceCell;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, OsFileSystem, VfsErrorKind};
use rscue_loader::modload::{self, CacheRegistry, Registry, TidyError, TidyOptions};
use rscue_loader::module::{Version, go_quote};
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CueRegistryConfig, LOCAL_MODULE_FILE, MODULE_FILE,
    ModFileError, ModFileParser, ModuleFile, UreqOciRegistryClient,
};

use super::module_root::find_module_root;
use crate::args::{ModTidyArgs, pflag_bool};
use crate::error::{CliError, path_error, read_path_error};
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

    /// Go `runModTidy`. Reads go through `fs`; writes and removals go to the OS file system.
    fn execute_with(
        &self,
        ctx: &mut CliContext<'_>,
        fs: &OsFileSystem,
        parser: &impl ModFileParser,
    ) -> Result<i32, CliError> {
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
        let root = find_module_root(fs, &ctx.work_dir)?;
        let registry = LazyRegistry {
            parser,
            inner: OnceCell::new(),
        };
        if check {
            modload::check_tidy(fs, parser, &root, &registry, Some(&options))
                .map_err(suggest_mod_command)?;
            return Ok(0);
        }

        let result = modload::tidy(fs, parser, &root, &registry, Some(&options))
            .map_err(suggest_mod_command)?;
        let module_path = root.join(MODULE_FILE);
        if let Some(module) = &result.module {
            let data = module.format();
            parser
                .parse_non_strict(Path::new("-"), &data)
                .map_err(|error| invalid_generated_file(&module_path, error))?;
            write_module_file(fs, &module_path, &data)?;
        }
        let local_path = root.join(LOCAL_MODULE_FILE);
        if let Some(local) = &result.local {
            let base = match result.module {
                Some(module) => module,
                None => {
                    let source = fs
                        .read_to_string(&module_path)
                        .map_err(|error| read_path_error(&module_path, error))?;
                    parser.parse_non_strict(Path::new(MODULE_FILE), &source)?
                }
            };
            let data = local
                .format_local(&base, parser)
                .map_err(|error| invalid_generated_file(&local_path, error))?;
            write_module_file(fs, &local_path, &data)?;
        } else {
            remove_local_file(fs, &local_path)?;
        }
        Ok(0)
    }
}

impl CliCommand for ModTidyCommand {
    fn name(&self) -> &'static str {
        "mod tidy"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        self.execute_with(ctx, &OsFileSystem, &CueModFileParser)
    }
}

fn parse_bool_flag(flag: &str, value: Option<&str>) -> Result<bool, CliError> {
    let value = value.unwrap_or("false");
    pflag_bool(value).map_err(|reason| {
        CliError::Plain(format!(
            "invalid argument {} for {} flag: {reason}",
            go_quote(value, '"'),
            go_quote(flag, '"')
        ))
    })
}

/// Go `suggestModCommand`.
pub(super) fn suggest_mod_command(error: TidyError) -> CliError {
    CliError::Plain(match error {
        TidyError::NotTidy(reason) if reason.is_empty() => {
            "module is not tidy, use 'cue mod tidy'".into()
        }
        TidyError::NotTidy(reason) => format!("module is not tidy, use 'cue mod tidy': {reason}"),
        error if error.is_no_language_version() => format!("{error}; run 'cue mod fix'"),
        error => error.to_string(),
    })
}

fn invalid_generated_file(path: &Path, error: ModFileError) -> CliError {
    CliError::Plain(format!(
        "internal error: invalid module file generated for {}: {error}",
        path.display()
    ))
}

/// Go `writeModuleFile`, including creation of a new local file.
fn write_module_file(fs: &OsFileSystem, path: &Path, data: &str) -> Result<(), CliError> {
    let old = match fs.read_bytes(path) {
        Ok(old) => Some(old),
        Err(error) if error.kind != VfsErrorKind::NotFound => {
            return Err(read_path_error(path, error));
        }
        Err(_) => None,
    };
    write_file_if_changed(path, old.as_deref(), data)
}

/// Go `writeFileIfChanged`, preserving mtime on a no-op.
pub(super) fn write_file_if_changed(
    path: &Path,
    old: Option<&[u8]>,
    data: &str,
) -> Result<(), CliError> {
    if old == Some(data.as_bytes()) {
        return Ok(());
    }
    let mut file = File::create(path).map_err(|error| path_error("open", path, error))?;
    file.write_all(data.as_bytes())
        .map_err(|error| path_error("write", path, error))
}

/// Go `os.Remove` removes a file or empty directory.
fn remove_local_file(fs: &OsFileSystem, path: &Path) -> Result<(), CliError> {
    let result = if fs.is_dir_no_follow(path) {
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

/// Go `getLazyRegistry` and `modconfig.LazyRegistry`, initialized on its first use.
struct LazyRegistry<'a, P> {
    parser: &'a P,
    inner: OnceCell<Result<CacheRegistry<UreqOciRegistryClient, &'a P>, TidyError>>,
}

impl<P: ModFileParser> LazyRegistry<'_, P> {
    fn registry(&self) -> Result<&CacheRegistry<UreqOciRegistryClient, &P>, TidyError> {
        self.inner
            .get_or_init(|| new_registry(self.parser))
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// Go `getRegistry`, resolving the registry and cache configuration.
pub(super) fn new_registry<P: ModFileParser>(
    parser: P,
) -> Result<CacheRegistry<UreqOciRegistryClient, P>, TidyError> {
    let config = CueRegistryConfig::from_env().map_err(TidyError::RegistryConfig)?;
    let cache = CueCacheLayout::discover_from_env().ok_or_else(|| {
        let reason = if cfg!(any(target_os = "macos", target_os = "ios")) {
            "$HOME is not defined"
        } else {
            "neither $XDG_CACHE_HOME nor $HOME are defined"
        };
        TidyError::Other(format!(
            "cannot determine system cache directory (consider setting $CUE_CACHE_DIR): {reason}"
        ))
    })?;
    if let Some(path) = cache.mod_dir.parent()
        && fs::metadata(path).is_ok_and(|metadata| !metadata.is_dir())
    {
        return Err(TidyError::Other(format!(
            "{} is not a directory",
            go_quote(&path.to_string_lossy(), '"')
        )));
    }
    Ok(CacheRegistry::new(
        UreqOciRegistryClient::new(config),
        cache,
        parser,
    ))
}

impl<P: ModFileParser> Registry for LazyRegistry<'_, P> {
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
