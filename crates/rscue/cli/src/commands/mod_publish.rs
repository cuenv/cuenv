//! `rscue mod publish`: packages the current module and publishes it as an OCI image.

use rscue_loader::modload::CheckTidyArgs;
use rscue_loader::publish::PutModuleWithOptionsArgs;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};

use rscue_core::encoding::{JsonEscaping, write_json_escaped};
use rscue_core::{FileSystem, OsFileSystem, rawarg};
use rscue_loader::modload::{self, TidyOptions};
use rscue_loader::module::{self, Version, go_quote};
use rscue_loader::publish::{
    Metadata, PublishMode, PublishOutcome, PublishedModule, put_module_with_options,
};
use rscue_loader::vcs::{self, Vcs};
use rscue_loader::{
    CueModFileParser, CueRegistryConfig, LOCAL_MODULE_FILE, MODULE_FILE, ModFileParser, ModuleFile,
    SourceKind, UreqOciRegistryClient, modzip, semver,
};

use super::mod_common::{plain, registry_config_error, registry_with_config, suggest_mod_command};
use super::module_root::find_module_root;
use crate::args::ModPublishArgs;
use crate::error::{CliError, path_error, read_path_error};
use crate::traits::{CliCommand, CliContext, OutputSink};

/// Executes `rscue mod publish <version>`.
#[derive(Clone, Debug)]
pub struct ModPublishCommand {
    args: ModPublishArgs,
}

impl ModPublishCommand {
    #[must_use]
    /// Creates a new instance.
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
        let config = CueRegistryConfig::from_env().map_err(registry_config_error)?;
        let root = find_module_root(&fs, &ctx.work_dir)?;
        let registry = registry_with_config(&parser, config.clone()).map_err(plain)?;
        modload::check_tidy(CheckTidyArgs {
            fs: &fs,
            parser: &parser,
            root: &root,
            registry: &registry,
            options: Some(&TidyOptions::default()),
        })
        .map_err(suggest_mod_command)?;

        let path = root.join(MODULE_FILE);
        let source = fs
            .read_source(&path)
            .map_err(|error| read_path_error(&path, error))?;
        let file = parser.parse_strict(&path, &source)?;
        let version = publish_version(&file, &path, &self.args.version)?;
        let kind = source_kind(&file)?;

        let (temp_zip, mut zip_file) = TempZip::create()?;
        let metadata = match kind {
            SourceKind::Self_ => {
                modzip::create_from_dir(&mut zip_file, &fs, &root).map_err(plain)?;
                None
            }
            SourceKind::Git => Some(zip_vcs_source(ZipVcsSourceArgs {
                fs: &fs,
                root: &root,
                work_dir: &ctx.work_dir,
                kind,
                zip: &mut zip_file,
            })?),
        };
        let mut zip = Vec::new();
        zip_file
            .rewind()
            .and_then(|()| zip_file.read_to_end(&mut zip))
            .map_err(|error| path_error("read", &temp_zip.0, error))?;
        let client = UreqOciRegistryClient::new(config);
        let out_dir = self
            .args
            .out
            .as_deref()
            .filter(|dir| !dir.is_empty())
            .map(rawarg::path);
        let out_dir = out_dir.as_deref();
        let mode = match (self.args.json, out_dir, self.args.dry_run) {
            (true, out_dir, _) => PublishMode::Json { out_dir },
            (_, Some(dir), _) => PublishMode::Layout(dir),
            (_, _, true) => PublishMode::DryRun,
            _ => PublishMode::Push,
        };
        let result = put_module_with_options(PutModuleWithOptionsArgs {
            client: &client,
            module: &version,
            zip_bytes: &zip,
            metadata: metadata.as_ref(),
            mode,
        })
        .map_err(plain)?;
        if fs.exists(&root.join(LOCAL_MODULE_FILE)) {
            ctx.stderr.write_str(
                "note: cue.mod/local-module.cue is not published; it only affects local development\n",
            )?;
            ctx.stderr.flush()?;
        }
        match result {
            PublishOutcome::Json { published, files } => {
                write_publish_json(WritePublishJsonArgs {
                    out: ctx.stdout,
                    version: &version,
                    published: &published,
                    files: &files,
                })?;
            }
            PublishOutcome::Published(_) if let Some(dir) = out_dir => {
                ctx.stdout.write_str(&format!(
                    "wrote image for {version} to {}\n",
                    rawarg::decode(dir.as_os_str())
                ))?;
            }
            PublishOutcome::Published(published) => {
                let prefix = if self.args.dry_run { "dry-run " } else { "" };
                ctx.stdout.write_str(&format!(
                    "{prefix}published {version} to {}\n",
                    published.short_reference()
                ))?;
            }
        }
        ctx.stdout.flush()?;
        Ok(0)
    }
}

struct TempZip(PathBuf);

impl TempZip {
    fn create() -> Result<(Self, File), CliError> {
        let dir = std::env::temp_dir();
        let names = RandomState::new();
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut attempt = 0u32;
        loop {
            let path = dir.join(format!(
                "cue-publish-{}",
                u32::try_from(names.hash_one(attempt)).unwrap_or(u32::MAX)
            ));
            match options.open(&path) {
                Ok(file) => return Ok((Self(path), file)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    attempt = attempt.wrapping_add(1);
                }
                Err(error) => return Err(path_error("open", &path, error)),
            }
        }
    }
}

impl Drop for TempZip {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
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
        let path = go_quote(&rawarg::decode(path.as_os_str()), '"');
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

fn source_kind(file: &ModuleFile) -> Result<SourceKind, CliError> {
    if let Some(source) = &file.source {
        return Ok(source.kind);
    }
    let language = file.language.as_ref().map_or("", |lang| &lang.version);
    if semver::compare(language, "v0.9.0-alpha.2") == Ordering::Less {
        return Ok(SourceKind::Self_);
    }
    Err(plain(
        "publishing a module requires a source field in cue.mod/module.cue; choose a source with 'cue mod edit --source'",
    ))
}

struct ZipVcsSourceArgs<'a0, 'a1, 'a2, 'a3, Impl0: FileSystem, Impl1: Write> {
    fs: &'a0 Impl0,
    root: &'a1 Path,
    work_dir: &'a2 Path,
    kind: SourceKind,
    zip: &'a3 mut Impl1,
}

fn zip_vcs_source(
    ZipVcsSourceArgs {
        fs,
        root,
        work_dir,
        kind,
        zip,
    }: ZipVcsSourceArgs<'_, '_, '_, '_, impl FileSystem, impl Write>,
) -> Result<Metadata, CliError> {
    let vcs = vcs::new(fs, kind, root).map_err(plain)?;
    let kind = kind.as_str();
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

struct WritePublishJsonArgs<'a0, 'a1, 'a2, 'a3> {
    out: &'a0 mut dyn OutputSink,
    version: &'a1 Version,
    published: &'a2 PublishedModule,
    files: &'a3 [String],
}

fn write_publish_json(
    WritePublishJsonArgs {
        out,
        version,
        published,
        files,
    }: WritePublishJsonArgs<'_, '_, '_, '_>,
) -> Result<(), CliError> {
    out.write_str("{\n\t\"version\": ")?;
    write_json_string(out, &version.to_string())?;
    out.write_str(",\n\t\"ref\": ")?;
    write_json_string(out, &published.reference())?;
    if published.location.scheme == "http" {
        out.write_str(",\n\t\"insecure\": true")?;
    }
    out.write_str(",\n\t\"files\": [")?;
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
