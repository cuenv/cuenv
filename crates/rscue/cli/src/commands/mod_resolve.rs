//! `rscue mod resolve`: prints the registry reference each module resolves to, like Go
//! `cue mod resolve`.

use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::{CueModFileParser, CueRegistryConfig, ModFileParser, module};

use super::mod_common::{plain, registry_config_error};
use super::module_root::read_module_file;
use crate::args::ModResolveArgs;
use crate::error::CliError;
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod resolve [--deps] [module[@version] ...]`.
#[derive(Clone, Debug)]
pub struct ModResolveCommand {
    args: ModResolveArgs,
}

struct ModResolveCommandResolveDepsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    Impl0: FileSystem,
    Impl1: ModFileParser,
> {
    fs: &'a0 Impl0,
    parser: &'a1 Impl1,
    config: &'a2 CueRegistryConfig,
    ctx: &'a3 mut CliContext<'a4>,
}

impl ModResolveCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: ModResolveArgs) -> Self {
        Self { args }
    }

    /// Resolves every dependency, reporting failures without stopping.
    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn resolve_deps(
        &self,
        ModResolveCommandResolveDepsArgs {
            fs,
            parser,
            config,
            ctx,
        }: ModResolveCommandResolveDepsArgs<
            '_,
            '_,
            '_,
            '_,
            '_,
            impl FileSystem,
            impl ModFileParser,
        >,
    ) -> Result<i32, CliError> {
        let file = read_module_file(fs, parser, &ctx.work_dir)?;
        let mut failures = 0;
        for (key, dep) in &file.deps {
            let (base, _, _) = module::split_package_version(key);
            match reference(ReferenceArgs {
                config,
                base,
                version: dep.v.as_deref().unwrap_or(""),
                arg: key,
            }) {
                Ok(reference) => ctx.stdout.write_str(&format!("{key}: {reference}\n"))?,
                Err(message) => {
                    failures += 1;
                    ctx.stderr.write_str(&format!("{key}: {message}\n"))?;
                }
            }
        }
        if failures > 0 {
            return Err(CliError::Reported { count: failures });
        }
        Ok(0)
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn execute_with(
        &self,
        ctx: &mut CliContext<'_>,
        fs: &impl FileSystem,
        parser: &impl ModFileParser,
    ) -> Result<i32, CliError> {
        let config = CueRegistryConfig::from_env().map_err(registry_config_error)?;
        if self.args.deps {
            if !self.args.args.is_empty() {
                return Err(plain("cannot specify module arguments with --deps flag"));
            }
            return self.resolve_deps(ModResolveCommandResolveDepsArgs {
                fs,
                parser,
                config: &config,
                ctx,
            });
        }

        let current = [".".to_owned()];
        let args = if self.args.args.is_empty() {
            &current[..]
        } else {
            &self.args.args
        };
        let mut current_module = None;
        for arg in args {
            let arg = if arg == "." {
                if current_module.is_none() {
                    current_module = Some(read_module_file(fs, parser, &ctx.work_dir)?.module);
                }
                current_module.as_deref().unwrap()
            } else {
                arg
            };
            let invalid = |e: module::Error| plain(format!("invalid module path: {e}"));
            let (base, version) = if let Some((base, version)) = arg.split_once('@') {
                module::parse_version(arg).map_err(invalid)?;
                (base, version)
            } else {
                module::check_path_without_version(arg).map_err(invalid)?;
                (arg, "")
            };
            let reference = reference(ReferenceArgs {
                config: &config,
                base,
                version,
                arg,
            })
            .map_err(plain)?;
            ctx.stdout.write_str(&format!("{reference}\n"))?;
            ctx.stdout.flush()?;
        }
        Ok(0)
    }
}

struct ReferenceArgs<'a0, 'a1, 'a2, 'a3> {
    config: &'a0 CueRegistryConfig,
    base: &'a1 str,
    version: &'a2 str,
    arg: &'a3 str,
}

/// The OCI reference for `base@version`; the tag is left out without a version, as in Go.
fn reference(
    ReferenceArgs {
        config,
        base,
        version,
        arg,
    }: ReferenceArgs<'_, '_, '_, '_>,
) -> Result<String, String> {
    let location = config.resolve_for_display(base, version).ok_or_else(|| {
        format!(
            "no registry found for module {}",
            module::go_quote(arg, '"')
        )
    })?;
    let mut reference = format!("{}/{}", location.host, location.repository);
    if !version.is_empty() {
        reference.push(':');
        reference.push_str(&location.tag);
    }
    Ok(reference)
}

impl CliCommand for ModResolveCommand {
    fn name(&self) -> &'static str {
        "mod resolve"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        self.execute_with(ctx, &OsFileSystem, &CueModFileParser)
    }
}
