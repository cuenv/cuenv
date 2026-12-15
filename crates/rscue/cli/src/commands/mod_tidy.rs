//! `rscue mod tidy`: resolves and writes the published and local module files.

use rscue_loader::modload::{CheckTidyArgs, TidyArgs};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::modload::{self, CacheRegistry, Registry, TidyError, TidyOptions};
use rscue_loader::module::{Version, go_quote};
use rscue_loader::{
    CueModFileParser, LOCAL_MODULE_FILE, MODULE_FILE, ModFileError, ModFileParser, ModuleFile,
    UreqOciRegistryClient,
};

use super::mod_common::{
    new_registry, plain, read_optional, remove_local_file, suggest_mod_command,
    write_file_if_changed,
};
use super::module_root::find_module_root;
use crate::args::{ModTidyArgs, pflag_bool};
use crate::error::{CliError, read_path_error};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod tidy [--check] [--local-only]`.
#[derive(Clone, Debug)]
pub struct ModTidyCommand {
    args: ModTidyArgs,
}

impl ModTidyCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: ModTidyArgs) -> Self {
        Self { args }
    }

    /// Go `runModTidy`. Reads go through `fs`; writes and removals go to the OS file system.
    fn execute_with(
        &self,
        ctx: &mut CliContext<'_>,
        fs: OsFileSystem,
        parser: &impl ModFileParser,
    ) -> Result<i32, CliError> {
        let check = parse_bool_flag("--check", self.args.check.as_deref())?;
        let options = TidyOptions {
            local_only: parse_bool_flag("--local-only", self.args.local_only.as_deref())?,
        };
        if !self.args.args.is_empty() {
            return Err(plain(format!(
                "accepts 0 arg(s), received {}",
                self.args.args.len()
            )));
        }
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let registry = LazyRegistry {
            parser,
            inner: OnceCell::new(),
        };
        if check {
            modload::check_tidy(CheckTidyArgs {
                fs: &fs,
                parser,
                root: &root,
                registry: &registry,
                options: Some(&options),
            })
            .map_err(suggest_mod_command)?;
            return Ok(0);
        }

        let result = modload::tidy(TidyArgs {
            fs: &fs,
            parser,
            root: &root,
            registry: &registry,
            options: Some(&options),
        })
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
            let base = if let Some(module) = result.module {
                module
            } else {
                let source = fs
                    .read_source(&module_path)
                    .map_err(|error| read_path_error(&module_path, error))?;
                parser.parse_non_strict(Path::new(MODULE_FILE), &source)?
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
        self.execute_with(ctx, OsFileSystem, &CueModFileParser)
    }
}

fn parse_bool_flag(flag: &str, value: Option<&str>) -> Result<bool, CliError> {
    let value = value.unwrap_or("false");
    pflag_bool(value).map_err(|reason| {
        plain(format!(
            "invalid argument {} for {} flag: {reason}",
            go_quote(value, '"'),
            go_quote(flag, '"')
        ))
    })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn invalid_generated_file(path: &Path, error: ModFileError) -> CliError {
    plain(format!(
        "internal error: invalid module file generated for {}: {error}",
        path.display()
    ))
}

/// Go `writeModuleFile`, including creation of a new local file.
fn write_module_file(fs: OsFileSystem, path: &Path, data: &str) -> Result<(), CliError> {
    let old = read_optional(fs, path)?;
    write_file_if_changed(path, old.as_deref(), data)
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
