//! `rscue mod mirror`: copies modules and their dependencies between OCI registries.

use rscue_loader::mirror::MirrorArgs;
use std::borrow::Cow;

use rscue_core::OsFileSystem;
use rscue_loader::mirror::{MirrorOptions, mirror};
use rscue_loader::modload::{
    dep_versions, latest_version, module_for_import_path, module_versions,
};
use rscue_loader::module::{self, Version, go_quote};
use rscue_loader::{
    CueModFileParser, CueRegistryConfig, ModuleFile, OciRegistryClient, UreqOciRegistryClient,
    semver,
};

use super::mod_common::{plain, registry_config_error};
use super::module_root::read_module_file;
use crate::args::ModMirrorArgs;
use crate::error::CliError;
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue mod mirror [module...]`.
#[derive(Clone, Debug)]
pub struct ModMirrorCommand {
    args: ModMirrorArgs,
}

impl ModMirrorCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: ModMirrorArgs) -> Self {
        Self { args }
    }
}

impl CliCommand for ModMirrorCommand {
    fn name(&self) -> &'static str {
        "mod mirror"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let args = &self.args;
        if args.modules.is_empty() && !args.use_mod {
            return Err(plain("nothing to do; provide arguments or --mod"));
        }
        let source = registry(args.from.as_deref())?;
        let destination = registry(args.to.as_deref())?;
        let module_file = args
            .use_mod
            .then(|| read_module_file(&OsFileSystem, &CueModFileParser, &ctx.work_dir))
            .transpose()?;
        let modules: Cow<'_, [String]> = if let Some(file) = &module_file
            && args.modules.is_empty()
        {
            let implicit = dep_versions(file)
                .map_err(plain)?
                .into_iter()
                .map(|version| {
                    if args.all_versions {
                        version.base_path().to_owned()
                    } else {
                        version.to_string()
                    }
                })
                .collect();
            Cow::Owned(implicit)
        } else {
            Cow::Borrowed(&args.modules)
        };
        let versions = expand_modules(ExpandModulesArgs {
            source: &source,
            modules: &modules,
            module_file: module_file.as_ref(),
            all_versions: args.all_versions,
        })?;

        mirror(MirrorArgs {
            source: &source,
            destination: &destination,
            versions: &versions,
            options: MirrorOptions {
                follow_dependencies: !args.no_deps,
                dry_run: args.dry_run,
            },
            report: |line| {
                ctx.stdout
                    .write_str(line)
                    .map_err(|error| error.to_string().into())
            },
        })
        .map_err(plain)?;
        ctx.stdout.flush()?;
        Ok(0)
    }
}

fn registry(spec: Option<&str>) -> Result<UreqOciRegistryClient, CliError> {
    match spec.filter(|spec| !spec.is_empty()) {
        Some(spec) => CueRegistryConfig::parse(spec),
        None => CueRegistryConfig::from_env(),
    }
    .map(UreqOciRegistryClient::new)
    .map_err(registry_config_error)
}

struct ExpandModulesArgs<'a0, 'a1, 'a2, Impl0: OciRegistryClient> {
    source: &'a0 Impl0,
    modules: &'a1 [String],
    module_file: Option<&'a2 ModuleFile>,
    all_versions: bool,
}

fn expand_modules(
    ExpandModulesArgs {
        source,
        modules,
        module_file,
        all_versions,
    }: ExpandModulesArgs<'_, '_, '_, impl OciRegistryClient>,
) -> Result<Vec<Version>, CliError> {
    let mut expanded = Vec::new();
    for module in modules {
        let (path, version, has_version) = module::split_package_version(module);
        if has_version && semver::canonical(version) == version {
            expanded.push(module::parse_version(module).map_err(plain)?);
        } else if let Some(file) = module_file {
            expanded.push(
                module_for_import_path(file, path)
                    .map_err(plain)?
                    .ok_or_else(|| {
                        plain(format!(
                            "no version for {} found in module file",
                            go_quote(path, '"')
                        ))
                    })?,
            );
        } else {
            let versions = module_versions(source, module).map_err(plain)?;
            // Check availability before the all-versions branch to match Go's error order.
            let latest = latest_version(&versions)
                .ok_or_else(|| plain(format!("no versions found for module {module}")))?;
            if all_versions {
                for version in &versions {
                    expanded.push(module::new_version(path, version).map_err(plain)?);
                }
            } else {
                expanded.push(module::new_version(path, latest).map_err(plain)?);
            }
        }
    }
    Ok(expanded)
}
