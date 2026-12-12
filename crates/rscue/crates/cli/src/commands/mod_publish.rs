//! `rscue mod publish`: packages the current module and publishes it as an OCI image.

use std::cmp::Ordering;
use std::path::Path;

use rscue_core::encoding::{JsonEscaping, write_json_escaped};
use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::modload::{self, TidyOptions};
use rscue_loader::module::{self, Version, go_quote};
use rscue_loader::publish::{Metadata, PublishOptions, PublishedModule, put_module_with_options};
use rscue_loader::vcs::{self, Vcs};
use rscue_loader::{
    CueModFileParser, CueRegistryConfig, LOCAL_MODULE_FILE, LoaderError, MODULE_FILE,
    ModFileParser, ModuleFile, UreqOciRegistryClient, modzip, semver,
};

use super::mod_common::{registry_with_config, suggest_mod_command};
use super::module_root::find_module_root;
use crate::args::ModPublishArgs;
use crate::error::{CliError, plain_message, read_path_error};
use crate::traits::{CliCommand, CliContext, OutputSink};

/// Executes `rscue mod publish <version>`.
#[derive(Clone, Debug)]
pub struct ModPublishCommand {
    args: ModPublishArgs,
}

impl ModPublishCommand {
    pub fn new(args: ModPublishArgs) -> Self {
        Self { args }
    }
}

impl CliCommand for ModPublishCommand {
    fn name(&self) -> &'static str {
        "mod publish"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let fs = OsFileSystem;
        let parser = CueModFileParser;
        let config = CueRegistryConfig::from_env().map_err(|error| match error {
            LoaderError::RegistryConfigFile(error) => read_path_error(&error.path.clone(), error),
            error => plain(format!("bad value for registry: {}", plain_message(error))),
        })?;
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let registry = registry_with_config(&parser, config.clone()).map_err(plain)?;
        modload::check_tidy(
            &fs,
            &parser,
            &root,
            &registry,
            Some(&TidyOptions::default()),
        )
        .map_err(suggest_mod_command)?;

        let path = root.join(MODULE_FILE);
        let source = fs
            .read_to_string(&path)
            .map_err(|error| read_path_error(&path, error))?;
        let file = parser.parse_strict(&path, &source)?;
        let version = publish_version(&file, &path, &self.args.version)?;
        let kind = source_kind(&file)?;

        let mut zip = Vec::new();
        let metadata = if kind == "self" {
            modzip::create_from_dir(&mut zip, &fs, &root).map_err(plain)?;
            None
        } else {
            Some(zip_vcs_source(&fs, &root, &ctx.work_dir, kind, &mut zip)?)
        };
        let client = UreqOciRegistryClient::new(config);
        let out_dir = (!self.args.out.is_empty()).then(|| Path::new(&self.args.out));
        let result = put_module_with_options(
            &client,
            &version,
            &zip,
            metadata.as_ref(),
            PublishOptions {
                dry_run: self.args.dry_run,
                record_files: self.args.json,
                out_dir,
            },
        )
        .map_err(plain)?;
        if fs.exists(&root.join(LOCAL_MODULE_FILE)) {
            ctx.stderr.write_str(
                "note: cue.mod/local-module.cue is not published; it only affects local development\n",
            )?;
            ctx.stderr.flush()?;
        }
        if self.args.json {
            write_publish_json(ctx.stdout, &version, &result)?;
        } else if let Some(dir) = out_dir {
            ctx.stdout
                .write_str(&format!("wrote image for {version} to {}\n", dir.display()))?;
        } else {
            let prefix = if self.args.dry_run { "dry-run " } else { "" };
            ctx.stdout.write_str(&format!(
                "{prefix}published {version} to {}\n",
                result.short_reference()
            ))?;
        }
        ctx.stdout.flush()?;
        Ok(0)
    }
}

fn publish_version(file: &ModuleFile, path: &Path, version: &str) -> Result<Version, CliError> {
    let quoted = go_quote(version, '"');
    if !semver::is_valid(version) {
        return Err(plain(format!(
            "invalid publish version {quoted}; must be valid semantic version (see http://semver.org)"
        )));
    }
    if semver::canonical(version) != version {
        return Err(plain(format!(
            "publish version {quoted} is not in canonical form"
        )));
    }
    let major = file.major_version.as_deref().unwrap_or("v0");
    if semver::major(version) != major {
        let path = go_quote(&path.to_string_lossy(), '"');
        let quoted_major = go_quote(major, '"');
        let mismatch = if file.major_version.is_some() {
            format!("the major version {quoted_major} declared in {path}")
        } else {
            format!("implied major version {quoted_major} in {path}")
        };
        return Err(plain(format!(
            "publish version {quoted} does not match {mismatch}; must be {major}.N.N"
        )));
    }
    module::new_version(&file.qualified_module(), version)
        .map_err(|error| plain(format!("cannot form module version: {error}")))
}

fn source_kind(file: &ModuleFile) -> Result<&str, CliError> {
    if let Some(source) = &file.source {
        return Ok(&source.kind);
    }
    let language = file.language.as_ref().map_or("", |lang| &lang.version);
    if semver::compare(language, "v0.9.0-alpha.2") == Ordering::Less {
        return Ok("self");
    }
    Err(plain(
        "publishing a module requires a source field in cue.mod/module.cue; choose a source with 'cue mod edit --source'",
    ))
}

fn zip_vcs_source(
    fs: &impl FileSystem,
    root: &Path,
    work_dir: &Path,
    kind: &str,
    zip: &mut Vec<u8>,
) -> Result<Metadata, CliError> {
    let vcs = vcs::new(kind, root).map_err(plain)?;
    let status = vcs.status(&[root]).map_err(plain)?;
    if status.uncommitted {
        return Err(plain("VCS state is not clean"));
    }
    let files = vcs.list_files(root, &[]).map_err(plain)?;
    if !files.iter().any(|path| path == Path::new(MODULE_FILE)) {
        return Err(plain(format!(
            "{MODULE_FILE} is not tracked by {kind}; the module directory may be ignored"
        )));
    }
    let mut sources: Vec<_> = files
        .iter()
        .map(|path| (path.to_string_lossy(), root.join(path)))
        .collect();
    if root != vcs.root()
        && !files.iter().any(|path| path == Path::new("LICENSE"))
        && let Some(license) = vcs::root_license_file(fs, &vcs, work_dir).map_err(plain)?
    {
        sources.push(("LICENSE".into(), license));
    }
    let archive: Vec<_> = sources
        .iter()
        .map(|(path, source)| modzip::File { path, source })
        .collect();
    modzip::create(zip, fs, &archive).map_err(plain)?;
    Ok(Metadata {
        vcs_type: kind.into(),
        vcs_commit: status.revision,
        vcs_commit_time: status.commit_time,
    })
}

fn plain(error: impl ToString) -> CliError {
    CliError::Plain(error.to_string())
}

fn write_publish_json(
    out: &mut dyn OutputSink,
    version: &Version,
    published: &PublishedModule,
) -> Result<(), CliError> {
    out.write_str("{\n\t\"version\": ")?;
    write_json_string(out, &version.to_string())?;
    out.write_str(",\n\t\"ref\": ")?;
    write_json_string(out, &published.reference())?;
    if published.location.scheme == "http" {
        out.write_str(",\n\t\"insecure\": true")?;
    }
    out.write_str(",\n\t\"files\": [")?;
    let files = published.files.as_deref().expect("publish recorded files");
    for (index, path) in files.iter().enumerate() {
        if index != 0 {
            out.write_str(",")?;
        }
        out.write_str("\n\t\t")?;
        write_json_string(out, path)?;
    }
    out.write_str("\n\t]\n}\n")
}

fn write_json_string(out: &mut dyn OutputSink, value: &str) -> Result<(), CliError> {
    out.write_str("\"")?;
    write_json_escaped(value, JsonEscaping::StringWithHtml, |part| {
        out.write_str(part)
    })?;
    out.write_str("\"")
}
