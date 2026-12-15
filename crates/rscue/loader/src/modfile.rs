//! `cue.mod/module.cue` parsing and dependency resolution model.

use std::collections::BTreeMap;
use std::ops::Bound::{Included, Unbounded};
use std::path::Path;
use std::str::FromStr;

use crate::error::LoaderError;
use crate::import_path::{compare_semver, semver_major, split_module_version};
use crate::module::{go_quote, path_ancestors};

/// Path to the published module file, relative to the module root.
pub const MODULE_FILE: &str = "cue.mod/module.cue";
/// Path to the working module overlay, relative to the module root.
pub const LOCAL_MODULE_FILE: &str = "cue.mod/local-module.cue";

/// Errors from validating a module file for the module commands.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ModFileError {
    /// A module file omitted its language version.
    #[error("{0}")]
    NoLanguageVersion(String),
    /// A source parsing or decoding error.
    #[error(transparent)]
    Loader(#[from] LoaderError),
    /// A module file validation diagnostic.
    #[error("{0}")]
    Other(String),
}

impl ModFileError {
    /// Go's `Error()` for a CUE error list, as `%v` prints it when wrapping: the first
    /// error without its positions, then the number of further errors.
    #[must_use]
    pub fn summary(&self) -> String {
        let text = self.to_string();
        let mut lines = text.lines().peekable();
        let first = lines.next().unwrap_or_default();
        let first = match lines.peek() {
            Some(next) if next.starts_with("    ") => first.strip_suffix(':').unwrap_or(first),
            _ => first,
        };
        match lines.filter(|line| !line.starts_with("    ")).count() {
            0 => first.to_owned(),
            more => format!("{first} (and {more} more errors)"),
        }
    }
}

impl From<String> for ModFileError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// Parsed representation of `cue.mod/module.cue` (with optional `local-module.cue` overlay).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleFile {
    /// Raw `module` field value (may include or omit `@vN`, e.g. `"github.com/cuenv/cuenv"` or `"tartan.rawkode.academy/types@v0"`).
    pub module: String,
    /// Base module import path without `@vN` suffix.
    pub base_module: String,
    /// Explicit major version suffix declared on `module` if present (e.g. `Some("v0")`).
    pub major_version: Option<String>,
    /// `language` configuration block.
    pub language: Option<LanguageConfig>,
    /// `source` configuration block.
    pub source: Option<SourceConfig>,
    /// Optional `description` field.
    pub description: Option<String>,
    /// Declared dependencies keyed by `<base_path>@<major>` (e.g. `"github.com/cuenv/cuenv@v0"`).
    pub deps: BTreeMap<String, ModuleDep>,
    /// Tool-specific data, keyed by a module path or `legacy`, then by field name.
    pub custom: BTreeMap<String, BTreeMap<String, ModValue>>,
    /// Whether the source explicitly declared `custom`, even when it was empty.
    pub custom_present: bool,
}

/// `language` block inside `cue.mod/module.cue`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageConfig {
    /// The version.
    pub version: String,
}

/// `source` block inside `cue.mod/module.cue`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceConfig {
    /// The kind.
    pub kind: SourceKind,
}

/// Selects the files published for a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// The self variant.
    Self_,
    /// The git variant.
    Git,
}

impl SourceKind {
    #[must_use]
    /// Converts to str.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Self_ => "self",
            Self::Git => "git",
        }
    }
}

impl FromStr for SourceKind {
    type Err = String;

    fn from_str(kind: &str) -> Result<Self, Self::Err> {
        match kind {
            "self" => Ok(Self::Self_),
            "git" => Ok(Self::Git),
            _ => Err(format!("unrecognized source kind {}", go_quote(kind, '"'))),
        }
    }
}

/// Single dependency entry in `deps`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleDep {
    /// Resolved SemVer string (e.g. `"v0.86.0"`), or `None` when `null`/omitted in `local-module.cue`.
    pub v: Option<String>,
    /// Whether this major version is the default when imports omit `@vN`.
    pub default: bool,
    /// Optional local replacement directory or module path from `cue.mod/local-module.cue`.
    pub replace_with: Option<String>,
}

/// Resolved module dependency match for a concrete import path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDep {
    /// Matched dependency key (e.g. `"github.com/cuenv/cuenv@v0"`).
    pub module_key: String,
    /// Base module path without `@vN` (e.g. `"github.com/cuenv/cuenv"`).
    pub base_module: String,
    /// Major version (e.g. `"v0"`).
    pub major_version: String,
    /// Concrete version (e.g. `"v0.86.0"`), empty for a replace-only dependency.
    pub version: String,
    /// Sub-path relative to `base_module` (empty if importing the module root itself).
    pub sub_path: String,
    /// Optional replacement path.
    pub replace_with: Option<String>,
}

mod data;
mod format;
mod literal;
mod tidy;

use crate::modfile::data::{DecodeArgs, DecodeLegacyArgs};
pub(crate) use literal::go_number_type;
pub(crate) use tidy::{init_non_strict, tidy_module_path, validate_strict};

impl ModuleDep {
    pub(crate) fn import_version(&self) -> Option<&str> {
        self.v.as_deref().filter(|v| !v.is_empty()).or_else(|| {
            self.replace_with
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|_| "")
        })
    }
}

impl ModuleFile {
    pub(crate) fn set_module(&mut self, module: &str) {
        let (base, major) = split_module_version(module);
        module.clone_into(&mut self.module);
        base.clone_into(&mut self.base_module);
        self.major_version = major.map(str::to_owned);
    }

    /// This file as Go `cue` writes it (`modfile.Format`): canonical field order and layout.
    /// `description` is not written, as Go's module file has no such field.
    #[must_use]
    pub fn format(&self) -> String {
        format::module_file(self)
    }

    /// Formats a working module file and validates that the result can be read back.
    ///
    /// # Errors
    ///
    /// Returns an error if format checked fails.
    pub fn format_checked(&self) -> Result<String, ModFileError> {
        let formatted = self.format();
        tidy::validate_formatted(&formatted)?;
        Ok(formatted)
    }

    /// Ports Go's `modfile.FormatLocal`, omitting dependency versions and default
    /// markers that can be inherited from the published module file.
    ///
    /// # Errors
    ///
    /// Returns an error if format local fails.
    pub fn format_local(
        &self,
        base: &Self,
        parser: &impl ModFileParser,
    ) -> Result<String, ModFileError> {
        let formatted = format::local_module_file(self, base);
        parser.parse_local(Path::new("-"), &formatted, base)?;
        Ok(formatted)
    }

    /// Returns the module path with major version suffix if declared, otherwise `base_module`.
    #[must_use]
    pub fn qualified_module(&self) -> String {
        match &self.major_version {
            Some(maj) if !self.base_module.is_empty() => format!("{}@{}", self.base_module, maj),
            _ => self.base_module.clone(),
        }
    }

    /// Returns `Some(sub_path)` if `import_path` belongs to this module (`base_module` or `base_module/...`),
    /// respecting optional `explicit_major` when this module declares one.
    #[must_use]
    pub fn match_self_import<'a>(
        &self,
        import_path: &'a str,
        explicit_major: Option<&str>,
    ) -> Option<&'a str> {
        if self.base_module.is_empty() {
            return None;
        }
        if let (Some(want_maj), Some(have_maj)) = (explicit_major, &self.major_version)
            && want_maj != have_maj
        {
            return None;
        }
        if import_path == self.base_module {
            return Some("");
        }
        let rest = import_path.strip_prefix(&self.base_module)?;
        rest.strip_prefix('/')
    }

    /// Resolves `import_path` against `self.deps`, matching longest module prefix first.
    ///
    /// - When `explicit_major` is `Some("v0")`, requires `<prefix>@v0` in `deps`.
    /// - When `explicit_major` is `None`:
    ///   - If exactly one major version exists for `<prefix>`, selects it automatically.
    ///   - A replace-only entry provides no default major.
    ///   - If multiple major versions exist for `<prefix>`, selects the unique one with `default: true`.
    ///   - If multiple exist without a unique `default: true`, returns [`LoaderError::AmbiguousImport`].
    ///
    /// # Errors
    ///
    /// Returns an error if resolve dep fails.
    pub fn resolve_dep(
        &self,
        import_path: &str,
        explicit_major: Option<&str>,
    ) -> Result<Option<ResolvedDep>, LoaderError> {
        for prefix in path_ancestors(import_path) {
            let sub_path = if prefix.len() == import_path.len() {
                ""
            } else {
                &import_path[prefix.len() + 1..]
            };

            let candidate = if let Some(major) = explicit_major {
                self.deps.get_key_value(&format!("{prefix}@{major}"))
            } else {
                self.unqualified_dependency(prefix).map_err(|candidates| {
                    LoaderError::AmbiguousImport {
                        import_path: import_path.to_owned(),
                        candidates,
                    }
                })?
            };
            if let Some((key, dep)) = candidate
                && (explicit_major.is_some() || dep.import_version() != Some(""))
            {
                let major = split_module_version(key)
                    .1
                    .or_else(|| dep.v.as_deref().and_then(semver_major))
                    .unwrap_or("v0");
                let version = dep
                    .import_version()
                    .ok_or_else(|| LoaderError::ModuleNotFound {
                        module: prefix.to_owned(),
                        version: major.to_owned(),
                        reason: "dependency version is null".to_owned(),
                    })?;
                return Ok(Some(ResolvedDep {
                    module_key: key.clone(),
                    base_module: prefix.to_owned(),
                    major_version: major.to_owned(),
                    version: version.to_owned(),
                    sub_path: sub_path.to_owned(),
                    replace_with: dep.replace_with.clone(),
                }));
            }
        }
        Ok(None)
    }

    fn unqualified_dependency(
        &self,
        prefix: &str,
    ) -> Result<Option<(&String, &ModuleDep)>, Vec<String>> {
        let qualified_prefix = format!("{prefix}@");
        let qualified = self
            .deps
            .range::<str, _>((Included(qualified_prefix.as_str()), Unbounded))
            .take_while(|(path, _)| path.starts_with(&qualified_prefix))
            .filter(|(path, _)| split_module_version(path).0 == prefix);
        let mut candidates = self.deps.get_key_value(prefix).into_iter().chain(qualified);
        let Some(first) = candidates.next() else {
            return Ok(None);
        };
        let Some(second) = candidates.next() else {
            return Ok(Some(first));
        };
        let candidates: Vec<_> = [first, second].into_iter().chain(candidates).collect();
        let mut defaults = candidates.iter().copied().filter(|(_, dep)| dep.default);
        if let (Some(default), None) = (defaults.next(), defaults.next()) {
            return Ok(Some(default));
        }
        Err(candidates
            .into_iter()
            .map(|(path, _)| path.clone())
            .collect())
    }

    pub(crate) fn dependency_for_major(&self, path: &str) -> Option<&ModuleDep> {
        self.deps.get(path).or_else(|| {
            let (base, major) = split_module_version(path);
            self.deps
                .get(base)
                .filter(|dep| dep.v.as_deref().and_then(semver_major) == major)
        })
    }

    /// Default major for an unqualified import of this module or one of its dependencies.
    pub(crate) fn default_import_major(&self, prefix: &str) -> Option<&str> {
        if self.base_module == prefix {
            return Some(self.major_version.as_deref().unwrap_or("v0"));
        }
        let (_, dep) = self.unqualified_dependency(prefix).ok()??;
        semver_major(dep.v.as_deref()?)
    }

    /// Combines another module's `deps` into an MVS-style version map (choosing the
    /// maximum version per `<module>@<major>` key). An empty version takes precedence
    /// because a replace-only root is selected without a registry version.
    pub fn merge_mvs_versions(
        acc: &mut BTreeMap<String, String>,
        deps: &BTreeMap<String, ModuleDep>,
    ) {
        for (key, dep) in deps {
            let Some(ver) = dep.import_version() else {
                continue;
            };
            if key == "local" {
                continue;
            }
            let Ok(version) = crate::module::new_version(key, ver) else {
                continue;
            };
            crate::module::merge_version(
                acc.entry(version.path().to_owned()),
                ver,
                |left, right| crate::module::compare_mvs_versions(left, right, compare_semver),
            );
        }
    }
}

/// Trait for parsing `cue.mod/module.cue` files.
pub trait ModFileParser: Send + Sync {
    /// Parses `cue.mod/module.cue` (or `local-module.cue`) source into [`ModuleFile`].
    ///
    /// # Errors
    ///
    /// Returns an error if parse mod file fails.
    fn parse_mod_file(&self, path: &Path, source: &str) -> Result<ModuleFile, LoaderError>;

    /// Validates a published module file, requiring major versions in dependency paths.
    ///
    /// # Errors
    ///
    /// Returns an error if parse strict fails.
    fn parse_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError>;

    /// Validates a working module file, allowing dependencies without an explicit major version.
    ///
    /// # Errors
    ///
    /// Returns an error if parse non strict fails.
    fn parse_non_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError>;

    /// Validates a local overlay, inheriting metadata and omitted versions from the base file.
    ///
    /// # Errors
    ///
    /// Returns an error if parse local fails.
    fn parse_local(
        &self,
        path: &Path,
        source: &str,
        base: &ModuleFile,
    ) -> Result<ModuleFile, ModFileError>;
}

impl<P: ModFileParser + ?Sized> ModFileParser for &P {
    #[inline]
    fn parse_mod_file(&self, path: &Path, source: &str) -> Result<ModuleFile, LoaderError> {
        (**self).parse_mod_file(path, source)
    }

    #[inline]
    fn parse_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        (**self).parse_strict(path, source)
    }

    #[inline]
    fn parse_non_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        (**self).parse_non_strict(path, source)
    }

    #[inline]
    fn parse_local(
        &self,
        path: &Path,
        source: &str,
        base: &ModuleFile,
    ) -> Result<ModuleFile, ModFileError> {
        (**self).parse_local(path, source, base)
    }
}

impl<P: ModFileParser + ?Sized> ModFileParser for std::sync::Arc<P> {
    #[inline]
    fn parse_mod_file(&self, path: &Path, source: &str) -> Result<ModuleFile, LoaderError> {
        (**self).parse_mod_file(path, source)
    }

    #[inline]
    fn parse_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        (**self).parse_strict(path, source)
    }

    #[inline]
    fn parse_non_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        (**self).parse_non_strict(path, source)
    }

    #[inline]
    fn parse_local(
        &self,
        path: &Path,
        source: &str,
        base: &ModuleFile,
    ) -> Result<ModuleFile, ModFileError> {
        (**self).parse_local(path, source, base)
    }
}

/// Built-in parser for `cue.mod/module.cue` supporting CUE multi-label shorthands,
/// braced structs, comments, strings, booleans, `null`, lists, and `custom` sections.
#[derive(Copy, Clone, Debug, Default)]
pub struct CueModFileParser;

impl CueModFileParser {
    fn decode_fields(
        doc: &tidy::ModuleSource<'_>,
        root: &BTreeMap<String, ModValue>,
    ) -> Result<ModuleFile, LoaderError> {
        let path = doc.path;
        let mut mf = ModuleFile::default();
        if let Some(mod_val) = root.get("module") {
            let raw = mod_val
                .as_str()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'module' field must be a string".to_owned(),
                    span: None,
                })?;
            mf.set_module(raw);
        }

        if let Some(lang_val) = root.get("language") {
            let lang_map = lang_val
                .as_struct()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'language' field must be a struct".to_owned(),
                    span: None,
                })?;
            if let Some(ver_val) = lang_map.get("version") {
                let version = ver_val
                    .as_str()
                    .ok_or_else(|| LoaderError::InvalidModuleFile {
                        path: path.to_path_buf(),
                        message: "'language.version' must be a string".to_owned(),
                        span: None,
                    })?;
                mf.language = Some(LanguageConfig {
                    version: version.to_owned(),
                });
            }
        }

        if let Some(src_val) = root.get("source") {
            let src_map = src_val
                .as_struct()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'source' field must be a struct".to_owned(),
                    span: None,
                })?;
            if let Some(kind_val) = src_map.get("kind") {
                let kind = kind_val
                    .as_str()
                    .ok_or_else(|| LoaderError::InvalidModuleFile {
                        path: path.to_path_buf(),
                        message: "'source.kind' must be a string".to_owned(),
                        span: None,
                    })?;
                mf.source = Some(SourceConfig {
                    kind: doc
                        .source_kind(kind)
                        .map_err(LoaderError::PlainDiagnostic)?,
                });
            }
        }

        if let Some(desc_val) = root.get("description") {
            let desc = desc_val
                .as_str()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'description' must be a string".to_owned(),
                    span: None,
                })?;
            mf.description = Some(desc.to_owned());
        }

        if let Some(custom_val) = root.get("custom") {
            let invalid = |message: &str| LoaderError::InvalidModuleFile {
                path: path.to_path_buf(),
                message: message.to_owned(),
                span: None,
            };
            let custom = custom_val
                .as_struct()
                .ok_or_else(|| invalid("'custom' field must be a struct"))?;
            mf.custom_present = true;
            for (key, entry) in custom {
                let fields = entry
                    .as_struct()
                    .ok_or_else(|| invalid(&format!("'custom.{key}' must be a struct")))?;
                if fields.values().any(ModValue::contains_non_data) {
                    return Err(invalid(&format!("'custom.{key}' must be data only")));
                }
                mf.custom.insert(key.clone(), fields.clone());
            }
        }

        if let Some(deps_val) = root.get("deps") {
            let deps_map = deps_val
                .as_struct()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'deps' field must be a struct".to_owned(),
                    span: None,
                })?;
            for (dep_key, dep_val) in deps_map {
                let dep_obj =
                    dep_val
                        .as_struct()
                        .ok_or_else(|| LoaderError::InvalidModuleFile {
                            path: path.to_path_buf(),
                            message: format!("dependency '{dep_key}' must be a struct"),
                            span: None,
                        })?;
                let v = match dep_obj.get("v") {
                    Some(ModValue::Str(s)) => Some(s.clone()),
                    Some(ModValue::Null) | None => None,
                    Some(_) => {
                        return Err(LoaderError::InvalidModuleFile {
                            path: path.to_path_buf(),
                            message: format!("dependency '{dep_key}.v' must be a string or null"),
                            span: None,
                        });
                    }
                };
                let default = match dep_obj.get("default") {
                    Some(ModValue::Bool(b)) => *b,
                    None => false,
                    Some(_) => {
                        return Err(LoaderError::InvalidModuleFile {
                            path: path.to_path_buf(),
                            message: format!("dependency '{dep_key}.default' must be a bool"),
                            span: None,
                        });
                    }
                };
                let replace_with = match dep_obj.get("replaceWith") {
                    Some(ModValue::Str(s)) => Some(s.clone()),
                    None => None,
                    Some(_) => {
                        return Err(LoaderError::InvalidModuleFile {
                            path: path.to_path_buf(),
                            message: format!("dependency '{dep_key}.replaceWith' must be a string"),
                            span: None,
                        });
                    }
                };
                mf.deps.insert(
                    dep_key.clone(),
                    ModuleDep {
                        v,
                        default,
                        replace_with,
                    },
                );
            }
        }

        Ok(mf)
    }
}

/// Parses a static CUE data file (field/struct/list/string/bool literals, with
/// `a: b: c` shorthand and an optional enclosing `{ ... }`, so JSON is accepted too).
pub(crate) fn parse_static_cue(
    path: &Path,
    source: &str,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    let (parsed, arena) = data::validate(path, source)?;
    data::decode(DecodeArgs {
        path,
        source,
        file: &parsed,
        arena: &arena,
    })
}

pub(crate) fn parse_legacy_cue(
    path: &Path,
    source: &str,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    let (parsed, arena) = data::validate(path, source)?;
    data::decode_legacy(DecodeLegacyArgs {
        path,
        source,
        file: &parsed,
        arena: &arena,
    })
}

/// A data value read from a static CUE file such as `cue.mod/module.cue`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModValue {
    /// The struct variant.
    Struct(BTreeMap<String, Self>),
    /// The list variant.
    List(Vec<Self>),
    /// The str variant.
    Str(String),
    /// A bytes literal (`'...'`), escapes decoded.
    Bytes(Vec<u8>),
    /// A number literal exactly as written (`0x10`, `1_000`, `1.5e3`).
    Number(String),
    /// The bool variant.
    Bool(bool),
    /// The null variant.
    Null,
    /// Anything that is not data, such as a reference or an expression.
    Other,
}

impl ModValue {
    #[must_use]
    /// Converts to str.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    /// Converts to struct.
    pub fn as_struct(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Struct(m) => Some(m),
            _ => None,
        }
    }

    fn contains_non_data(&self) -> bool {
        match self {
            Self::Other => true,
            Self::Struct(fields) => fields.values().any(Self::contains_non_data),
            Self::List(items) => items.iter().any(Self::contains_non_data),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_world_module_files_and_shorthand_syntax() {
        let ra_src = r#"
module: "github.com/rawkode-academy/rawkode-academy"
language: {
	version: "v0.18.0"
}
deps: {
	"github.com/cuenv/cuenv@v0": {
		v: "v0.86.0"
	}
}
"#;
        let mf = CueModFileParser
            .parse_mod_file(Path::new("cue.mod/module.cue"), ra_src)
            .unwrap();
        assert_eq!(mf.module, "github.com/rawkode-academy/rawkode-academy");
        assert_eq!(mf.base_module, "github.com/rawkode-academy/rawkode-academy");
        assert_eq!(mf.language.as_ref().unwrap().version, "v0.18.0");
        assert_eq!(
            mf.deps["github.com/cuenv/cuenv@v0"].v.as_deref(),
            Some("v0.86.0")
        );

        let dep = mf
            .resolve_dep("github.com/cuenv/cuenv/schema", None)
            .unwrap()
            .unwrap();
        assert_eq!(dep.base_module, "github.com/cuenv/cuenv");
        assert_eq!(dep.version, "v0.86.0");
        assert_eq!(dep.sub_path, "schema");

        // Shorthand multi-label form used by tartan sub-modules
        let kanban_src = r#"
module: "tartan.rawkode.academy/kanban@v0"
language: version: "v0.14.1"
source: kind:      "self"
deps: {
	"tartan.rawkode.academy/issues@v0": v: "v0.10.0"
	"tartan.rawkode.academy/types@v0": v:  "v0.2.0"
}
"#;
        let kmf = CueModFileParser
            .parse_mod_file(Path::new("kanban/cue.mod/module.cue"), kanban_src)
            .unwrap();
        assert_eq!(kmf.base_module, "tartan.rawkode.academy/kanban");
        assert_eq!(kmf.major_version.as_deref(), Some("v0"));
        assert_eq!(kmf.language.as_ref().unwrap().version, "v0.14.1");
        assert_eq!(kmf.source.as_ref().unwrap().kind, SourceKind::Self_);
        assert_eq!(
            kmf.deps["tartan.rawkode.academy/issues@v0"].v.as_deref(),
            Some("v0.10.0")
        );
    }

    #[test]
    fn resolves_default_major_versions_and_detects_ambiguity() {
        let src = r#"
module: "example.com/app@v0"
language: version: "v0.18.0"
deps: {
    "example.com/lib@v0": {
        v: "v0.4.0"
    }
    "example.com/lib@v1": {
        v: "v1.2.0"
        default: true
    }
    "example.com/ambig@v0": { v: "v0.1.0" }
    "example.com/ambig@v1": { v: "v1.0.0" }
}
"#;
        let mf = CueModFileParser
            .parse_mod_file(Path::new("cue.mod/module.cue"), src)
            .unwrap();
        let def = mf
            .resolve_dep("example.com/lib/sub", None)
            .unwrap()
            .unwrap();
        assert_eq!(def.major_version, "v1");
        assert_eq!(def.version, "v1.2.0");

        let explicit_v0 = mf
            .resolve_dep("example.com/lib/sub", Some("v0"))
            .unwrap()
            .unwrap();
        assert_eq!(explicit_v0.version, "v0.4.0");

        assert!(matches!(
            mf.resolve_dep("example.com/ambig", None),
            Err(LoaderError::AmbiguousImport { .. })
        ));
    }
}
