//! CUE module-file migration and ordered edits.

use std::path::Path;

use rscue_core::rawarg;

use crate::cueversion::{LANGUAGE_VERSION, check_language_version};
use crate::modfile::{
    CueModFileParser, LOCAL_MODULE_FILE, MODULE_FILE, ModFileError, ModFileParser, ModuleFile,
    SourceConfig, SourceKind,
};
use crate::module::{self, Version, go_quote};
use crate::replacement::{directive, replace_target, version};

mod legacy;
pub use legacy::fix_legacy;

/// A validated `cue mod edit` operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleEdit(Edit);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Source(Option<SourceKind>),
    LanguageVersion(String),
    Module(String),
    Require(Version),
    DropRequire(String),
    Replace { path: String, target: String },
    DropReplace(String),
}

impl ModuleEdit {
    /// Returns the source.
    ///
    /// # Errors
    ///
    /// Returns an error if source fails.
    pub fn source(arg: &str) -> Result<Self, String> {
        Ok(Self(Edit::Source(Some(arg.parse()?))))
    }

    #[must_use]
    /// Drops source.
    pub fn drop_source() -> Self {
        Self(Edit::Source(None))
    }

    /// Returns the language version.
    ///
    /// # Errors
    ///
    /// Returns an error if language version fails.
    pub fn language_version(arg: &str) -> Result<Self, String> {
        let version = if arg == "current" {
            LANGUAGE_VERSION
        } else {
            arg
        };
        Ok(Self(Edit::LanguageVersion(
            check_language_version(version)?.to_owned(),
        )))
    }

    /// Returns the module.
    ///
    /// # Errors
    ///
    /// Returns an error if module fails.
    pub fn module(arg: &str) -> Result<Self, String> {
        module::check_path(arg).map_err(|err| err.to_string())?;
        Ok(Self(Edit::Module(arg.to_owned())))
    }

    /// Returns the require.
    ///
    /// # Errors
    ///
    /// Returns an error if require fails.
    pub fn require(arg: &str) -> Result<Self, String> {
        let version = module::parse_version(arg).map_err(|err| err.to_string())?;
        Ok(Self(Edit::Require(version)))
    }

    /// Drops require.
    ///
    /// # Errors
    ///
    /// Returns an error if drop require fails.
    pub fn drop_require(arg: &str) -> Result<Self, String> {
        module::check_path(arg).map_err(|err| err.to_string())?;
        Ok(Self(Edit::DropRequire(arg.to_owned())))
    }

    /// Returns the replace.
    ///
    /// # Errors
    ///
    /// Returns an error if replace fails.
    pub fn replace(arg: &str) -> Result<Self, String> {
        let (path, target) = arg.split_once('=').ok_or_else(|| {
            format!(
                "invalid replace {}: missing '=' (want path@majorversion=replacement)",
                go_quote(arg, '"')
            )
        })?;
        let module = module::new_version(path, "").map_err(|err| err.to_string())?;
        replace_target(target)
            .map_err(|err| format!("invalid replacement {}: {err}", go_quote(target, '"')))?;
        Ok(Self(Edit::Replace {
            path: module.path().to_owned(),
            target: rawarg::to_valid_utf8(target).into_owned(),
        }))
    }

    /// Drops replace.
    ///
    /// # Errors
    ///
    /// Returns an error if drop replace fails.
    pub fn drop_replace(arg: &str) -> Result<Self, String> {
        let module = module::new_version(arg, "").map_err(|err| err.to_string())?;
        Ok(Self(Edit::DropReplace(module.path().to_owned())))
    }

    /// Whether this edit targets `local-module.cue`.
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(&self.0, Edit::Replace { .. } | Edit::DropReplace(_))
    }
}

/// Formatted module and the requested change to its local overlay.
#[derive(Debug, PartialEq, Eq)]
pub struct EditedFiles {
    /// The module.
    pub module: String,
    /// The local.
    pub local: LocalChange,
}

/// The effect of the edits on `local-module.cue`.
#[derive(Debug, PartialEq, Eq)]
pub enum LocalChange {
    /// Leave `local-module.cue` as it is, or absent.
    Unchanged,
    /// Write `local-module.cue` with this content.
    Write(String),
    /// Remove the existing `local-module.cue`: no replacement remains.
    Remove,
}

/// Arguments for [`edit_module_files`].
pub struct EditModuleFilesArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `module_root` argument.
    pub module_root: &'a0 Path,
    /// The `module_source` argument.
    pub module_source: &'a1 str,
    /// The `local_source` argument.
    pub local_source: Option<&'a2 str>,
    /// The `edits` argument.
    pub edits: &'a3 [ModuleEdit],
}

/// Applies both groups of edits to the supplied source files.
///
/// # Errors
///
/// Returns an error if edit module files fails.
pub fn edit_module_files(
    EditModuleFilesArgs {
        module_root,
        module_source,
        local_source,
        edits,
    }: EditModuleFilesArgs<'_, '_, '_, '_>,
) -> Result<EditedFiles, ModFileError> {
    let (base, module) = edit_module_file(module_root, module_source, edits)?;
    let local = edit_local_module_file(EditLocalModuleFileArgs {
        module_root,
        base: &base,
        local_source,
        edits,
    })?;
    Ok(EditedFiles { module, local })
}

/// Applies and validates the published module edits. The caller can write the
/// result before loading the overlay, in the same order as `cue mod edit`.
///
/// # Errors
///
/// Returns an error if edit module file fails.
pub fn edit_module_file(
    module_root: &Path,
    module_source: &str,
    edits: &[ModuleEdit],
) -> Result<(ModuleFile, String), ModFileError> {
    let mut file =
        CueModFileParser.parse_non_strict(&module_root.join(MODULE_FILE), module_source)?;
    for edit in edits {
        match &edit.0 {
            Edit::Source(kind) => file.source = kind.map(|kind| SourceConfig { kind }),
            Edit::LanguageVersion(version) => {
                file.language
                    .get_or_insert_default()
                    .version
                    .clone_from(version);
            }
            Edit::Module(path) => file.set_module(path),
            Edit::Require(version) => {
                let path = rawarg::to_valid_utf8(version.path()).into_owned();
                file.deps.entry(path).or_default().v = Some(version.version().to_owned());
            }
            Edit::DropRequire(path) => {
                file.deps.remove(path);
            }
            Edit::Replace { .. } | Edit::DropReplace(_) => {}
        }
    }
    let formatted = file.format_checked()?;
    Ok((file, formatted))
}

/// Arguments for [`edit_local_module_file`].
pub struct EditLocalModuleFileArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `module_root` argument.
    pub module_root: &'a0 Path,
    /// The `base` argument.
    pub base: &'a1 ModuleFile,
    /// The `local_source` argument.
    pub local_source: Option<&'a2 str>,
    /// The `edits` argument.
    pub edits: &'a3 [ModuleEdit],
}

/// Applies replacement edits using the edited module as the base of the overlay.
///
/// # Errors
///
/// Returns an error if edit local module file fails.
pub fn edit_local_module_file(
    EditLocalModuleFileArgs {
        module_root,
        base,
        local_source,
        edits,
    }: EditLocalModuleFileArgs<'_, '_, '_, '_>,
) -> Result<LocalChange, ModFileError> {
    if !edits.iter().any(ModuleEdit::is_local) {
        return Ok(LocalChange::Unchanged);
    }
    let parser = CueModFileParser;
    let mut local = match local_source {
        Some(source) => parser.parse_local(&module_root.join(LOCAL_MODULE_FILE), source, base)?,
        None => base.clone(),
    };
    for edit in edits {
        match &edit.0 {
            Edit::Replace { path, target } => {
                local.deps.entry(path.clone()).or_default().replace_with = Some(target.clone());
            }
            Edit::DropReplace(path) => {
                if let Some(dep) = local.deps.get_mut(path) {
                    dep.replace_with = None;
                    if version(dep).is_none() {
                        local.deps.remove(path);
                    }
                }
            }
            _ => {}
        }
    }
    if local.deps.values().any(|dep| directive(dep).is_some()) {
        local.format_local(base, &parser).map(LocalChange::Write)
    } else if local_source.is_some() {
        Ok(LocalChange::Remove)
    } else {
        Ok(LocalChange::Unchanged)
    }
}
