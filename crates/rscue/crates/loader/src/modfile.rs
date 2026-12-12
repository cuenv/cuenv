//! `cue.mod/module.cue` parsing and dependency resolution model.

use std::collections::BTreeMap;
use std::ops::Bound::{Included, Unbounded};
use std::path::Path;

use crate::error::LoaderError;
use crate::import_path::{compare_semver, semver_major, split_module_version};
use crate::scan_cursor::ByteCursor;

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
}

/// `language` block inside `cue.mod/module.cue`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageConfig {
    pub version: String,
}

/// `source` block inside `cue.mod/module.cue`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceConfig {
    pub kind: String,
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

pub(crate) use tidy::{init_non_strict, tidy_module_path};

impl ModuleDep {
    pub(crate) fn import_version(&self) -> Option<&str> {
        self.v
            .as_deref()
            .filter(|v| !v.is_empty())
            .or_else(|| self.replace_with.as_deref().filter(|v| !v.is_empty()).map(|_| ""))
    }
}

impl ModuleFile {
    /// This file as Go `cue` writes it (`modfile.Format`): canonical field order and layout.
    /// `description` is not written, as Go's module file has no such field.
    pub fn format(&self) -> String {
        format::module_file(self)
    }

    /// Formats a working module file and validates that the result can be read back.
    pub fn format_checked(&self) -> Result<String, ModFileError> {
        let formatted = self.format();
        tidy::validate_formatted(&formatted)?;
        Ok(formatted)
    }

    /// Ports Go's `modfile.FormatLocal`, omitting dependency versions and default
    /// markers that can be inherited from the published module file.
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
    pub fn qualified_module(&self) -> String {
        match &self.major_version {
            Some(maj) if !self.base_module.is_empty() => format!("{}@{}", self.base_module, maj),
            _ => self.base_module.clone(),
        }
    }

    /// Returns `Some(sub_path)` if `import_path` belongs to this module (`base_module` or `base_module/...`),
    /// respecting optional `explicit_major` when this module declares one.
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
    pub fn resolve_dep(
        &self,
        import_path: &str,
        explicit_major: Option<&str>,
    ) -> Result<Option<ResolvedDep>, LoaderError> {
        // Walk prefixes from longest to shortest: a/b/c, a/b, a
        let mut prefix = import_path;
        loop {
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
                let version = dep.import_version().ok_or_else(|| LoaderError::ModuleNotFound {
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

            match prefix.rfind('/') {
                Some(idx) => prefix = &prefix[..idx],
                None => break,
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
        Err(candidates.into_iter().map(|(path, _)| path.clone()).collect())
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

    /// Merges a `cue.mod/local-module.cue` overlay onto `self` per CUE module semantics.
    pub fn apply_local_overlay(
        &mut self,
        local: ModuleFile,
        local_path: &Path,
    ) -> Result<(), LoaderError> {
        if !local.base_module.is_empty() && local.base_module != self.base_module {
            return Err(LoaderError::InvalidModuleFile {
                path: local_path.to_path_buf(),
                message: format!(
                    "module path '{}' in local-module.cue does not match '{}'",
                    local.module, self.module
                ),
                span: None,
            });
        }
        let mut merged_deps = BTreeMap::new();
        for (key, mut dep) in local.deps {
            if let Some(base_dep) = self.deps.get(&key) {
                if base_dep.default {
                    dep.default = true;
                }
                if dep.v.is_none() {
                    dep.v = base_dep.v.clone();
                }
            }
            if dep.v.is_none() && dep.replace_with.is_none() {
                return Err(LoaderError::InvalidModuleFile {
                    path: local_path.to_path_buf(),
                    message: format!(
                        "dependency '{key}' in local-module.cue has no version and is absent from module.cue"
                    ),
                    span: None,
                });
            }
            merged_deps.insert(key, dep);
        }
        self.deps = merged_deps;
        Ok(())
    }

    /// Combines another module's `deps` into an MVS-style version map (choosing the
    /// maximum version per `<module>@<major>` key). An empty version takes precedence
    /// because a replace-only root is selected without a registry version.
    pub fn merge_mvs_versions(acc: &mut BTreeMap<String, String>, deps: &BTreeMap<String, ModuleDep>) {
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
    fn parse_mod_file(&self, path: &Path, source: &str) -> Result<ModuleFile, LoaderError>;

    /// Validates a published module file, requiring major versions in dependency paths.
    fn parse_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError>;

    /// Validates a working module file, allowing dependencies without an explicit major version.
    fn parse_non_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError>;

    /// Validates a local overlay, inheriting metadata and omitted versions from the base file.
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
        path: &Path,
        root: &BTreeMap<String, ModValue>,
    ) -> Result<ModuleFile, LoaderError> {
        let mut mf = ModuleFile::default();
        if let Some(mod_val) = root.get("module") {
            let raw = mod_val
                .as_str()
                .ok_or_else(|| LoaderError::InvalidModuleFile {
                    path: path.to_path_buf(),
                    message: "'module' field must be a string".to_owned(),
                    span: None,
                })?;
            let (base, maj) = split_module_version(raw);
            mf.module = raw.to_owned();
            mf.base_module = base.to_owned();
            mf.major_version = maj.map(str::to_owned);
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
                    kind: kind.to_owned(),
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
                let dep_obj = dep_val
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
                            message: format!(
                                "dependency '{dep_key}.replaceWith' must be a string"
                            ),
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
    let mut p = ModParser::new(path, source);
    p.static_data = true;
    p.cursor.skip_trivia(true);
    if p.cursor.peek() != Some(b'{') {
        return p.parse_file_struct();
    }
    let root = p.parse_struct_body()?;
    p.cursor.skip_trivia(true);
    if p.cursor.pos < p.cursor.bytes.len() {
        return Err(p.err("unexpected content after top-level struct"));
    }
    Ok(root)
}

/// A data value read from a static CUE file such as `cue.mod/module.cue`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModValue {
    Struct(BTreeMap<String, ModValue>),
    List(Vec<ModValue>),
    Str(String),
    /// A bytes literal (`'...'`), escapes decoded.
    Bytes(Vec<u8>),
    /// A number literal exactly as written (`0x10`, `1_000`, `1.5e3`).
    Number(String),
    Bool(bool),
    Null,
    /// Anything that is not data, such as a reference or an expression.
    Other,
}

impl ModValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&BTreeMap<String, ModValue>> {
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

fn insert_nested(
    target: &mut BTreeMap<String, ModValue>,
    path: &[String],
    val: ModValue,
    file_path: &Path,
) -> Result<(), LoaderError> {
    if path.is_empty() {
        return Ok(());
    }
    if path.len() == 1 {
        let key = &path[0];
        match (target.get_mut(key), val) {
            (Some(ModValue::Struct(existing)), ModValue::Struct(incoming)) => {
                merge_struct(existing, incoming, file_path)?;
            }
            (Some(existing), incoming) if *existing == incoming => {}
            (Some(_), _) => {
                return Err(LoaderError::InvalidModuleFile {
                    path: file_path.to_path_buf(),
                    message: format!("conflicting duplicate field '{key}'"),
                    span: None,
                });
            }
            (None, v) => {
                target.insert(key.clone(), v);
            }
        }
        return Ok(());
    }
    let key = &path[0];
    let entry = target
        .entry(key.clone())
        .or_insert_with(|| ModValue::Struct(BTreeMap::new()));
    match entry {
        ModValue::Struct(sub) => insert_nested(sub, &path[1..], val, file_path),
        _ => Err(LoaderError::InvalidModuleFile {
            path: file_path.to_path_buf(),
            message: format!("field '{key}' cannot be unified as both scalar and struct"),
            span: None,
        }),
    }
}

fn merge_struct(
    dst: &mut BTreeMap<String, ModValue>,
    src: BTreeMap<String, ModValue>,
    file_path: &Path,
) -> Result<(), LoaderError> {
    for (k, v) in src {
        insert_nested(dst, &[k], v, file_path)?;
    }
    Ok(())
}

struct ModParser<'a> {
    path: &'a Path,
    cursor: ByteCursor<'a>,
    static_data: bool,
}

impl<'a> ModParser<'a> {
    fn new(path: &'a Path, src: &'a str) -> Self {
        Self {
            path,
            cursor: ByteCursor::new(src),
            static_data: false,
        }
    }

    fn err(&self, message: impl Into<String>) -> LoaderError {
        LoaderError::InvalidModuleFile {
            path: self.path.to_path_buf(),
            message: message.into(),
            span: None,
        }
    }

    fn parse_file_struct(&mut self) -> Result<BTreeMap<String, ModValue>, LoaderError> {
        let mut map = BTreeMap::new();
        loop {
            self.cursor.skip_trivia(true);
            if self.cursor.pos >= self.cursor.bytes.len() {
                break;
            }
            if self.cursor.peek() == Some(b'@') {
                self.skip_attr()?;
                continue;
            }
            self.parse_field_into(&mut map)?;
        }
        Ok(map)
    }

    fn parse_struct_body(&mut self) -> Result<BTreeMap<String, ModValue>, LoaderError> {
        self.expect_byte(b'{')?;
        let mut map = BTreeMap::new();
        loop {
            self.cursor.skip_trivia(true);
            if self.cursor.peek() == Some(b'}') {
                self.cursor.pos += 1;
                break;
            }
            if self.cursor.pos >= self.cursor.bytes.len() {
                return Err(self.err("unterminated '{'"));
            }
            if self.cursor.peek() == Some(b'@') {
                self.skip_attr()?;
                continue;
            }
            self.parse_field_into(&mut map)?;
        }
        Ok(map)
    }

    fn parse_field_into(&mut self, map: &mut BTreeMap<String, ModValue>) -> Result<(), LoaderError> {
        let mut labels = Vec::new();
        let mut optional = false;
        // Hidden fields (`_x`) are not data, so Go `cue` ignores them; definitions are an error.
        let mut regular = true;
        loop {
            self.cursor.skip_trivia(false);
            let unquoted = |p: &Self| {
                !matches!(
                    p.cursor.bytes.get(p.cursor.pos + 1),
                    Some(b'"' | b'\'' | b'#')
                )
            };
            match self.cursor.peek() {
                Some(b'#') if unquoted(self) => {
                    return Err(self.err("definitions not allowed in data mode"));
                }
                Some(b'_') if unquoted(self) => regular = false,
                _ => {}
            }
            let label = self.parse_label()?;
            labels.push(label);
            self.cursor.skip_trivia(false);
            // An optional label anywhere in a shorthand path constrains a route
            // without declaring it. Parse the value but omit it from static data.
            optional |= self.cursor.peek() == Some(b'?');
            if matches!(self.cursor.peek(), Some(b'?' | b'!')) {
                regular &= self.cursor.peek() != Some(b'?');
                self.cursor.pos += 1;
                self.cursor.skip_trivia(false);
            }
            if self.cursor.peek() != Some(b':') {
                return Err(self.err("expected ':' after field label"));
            }
            self.cursor.pos += 1;
            self.cursor.skip_trivia(false);
            // Look ahead: if next token starts another label followed by `:`, handle multi-label shorthand
            if self.is_next_label_field() {
                continue;
            }
            break;
        }
        let val = self.parse_value()?;
        // Skip optional trailing field attributes `@foo(...)`
        loop {
            self.skip_horizontal_ws();
            if self.cursor.peek() == Some(b'@') {
                self.skip_attr()?;
            } else {
                break;
            }
        }
        if !regular || (self.static_data && optional) {
            return Ok(());
        }
        insert_nested(map, &labels, val, self.path)
    }

    fn is_next_label_field(&self) -> bool {
        let mut probe = ModParser {
            path: self.path,
            cursor: self.cursor,
            static_data: self.static_data,
        };
        if probe.parse_label().is_err() {
            return false;
        }
        probe.cursor.skip_trivia(false);
        if matches!(probe.cursor.peek(), Some(b'?' | b'!')) {
            probe.cursor.pos += 1;
            probe.cursor.skip_trivia(false);
        }
        probe.cursor.peek() == Some(b':')
    }

    fn parse_label(&mut self) -> Result<String, LoaderError> {
        match self.cursor.peek() {
            Some(b'#')
                if !matches!(
                    self.cursor.bytes.get(self.cursor.pos + 1),
                    Some(b'"' | b'\'' | b'#')
                ) =>
            {
                self.parse_ident()
            }
            Some(b'"' | b'\'' | b'#') => self.parse_string(),
            Some(_) => self.parse_ident(),
            None => Err(self.err("unexpected EOF while expecting field label")),
        }
    }

    fn parse_value(&mut self) -> Result<ModValue, LoaderError> {
        self.cursor.skip_trivia(false);
        if matches!(self.cursor.bytes.get(self.cursor.pos..self.cursor.pos + 2), Some(b"#{" | b"#[")) {
            self.cursor.pos += 1;
        }
        match self.cursor.peek() {
            Some(b'{') => Ok(ModValue::Struct(self.parse_struct_body()?)),
            Some(b'[') => Ok(ModValue::List(self.parse_list()?)),
            Some(b'"' | b'\'' | b'#') => {
                let (is_bytes, raw) = self.scan_literal()?;
                if is_bytes {
                    rscue_parser::unquote_bytes(raw)
                        .map(ModValue::Bytes)
                        .map_err(|err| self.err(err.to_string()))
                } else {
                    rscue_parser::unquote_string(raw)
                        .map(ModValue::Str)
                        .map_err(|err| self.err(err.to_string()))
                }
            }
            Some(b'0'..=b'9' | b'-' | b'+' | b'.') => {
                let start = self.cursor.pos;
                self.skip_number();
                Ok(ModValue::Number(
                    self.cursor.src[start..self.cursor.pos].to_owned(),
                ))
            }
            Some(_) => {
                let ident = self.parse_ident()?;
                match ident.as_str() {
                    "true" => Ok(ModValue::Bool(true)),
                    "false" => Ok(ModValue::Bool(false)),
                    "null" => Ok(ModValue::Null),
                    _ => Ok(ModValue::Other),
                }
            }
            None => Err(self.err("unexpected EOF while expecting value")),
        }
    }

    fn parse_list(&mut self) -> Result<Vec<ModValue>, LoaderError> {
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        loop {
            self.cursor.skip_trivia(true);
            if self.cursor.peek() == Some(b']') {
                self.cursor.pos += 1;
                break;
            }
            if self.cursor.pos >= self.cursor.bytes.len() {
                return Err(self.err("unterminated '['"));
            }
            items.push(self.parse_value()?);
        }
        Ok(items)
    }

    fn parse_ident(&mut self) -> Result<String, LoaderError> {
        let start = self.cursor.pos;
        let rest = &self.cursor.src[self.cursor.pos..];
        let mut end = 0usize;
        for (idx, ch) in rest.char_indices() {
            if idx == 0 {
                if !(ch == '_' || ch == '$' || ch == '#' || ch.is_alphabetic()) {
                    break;
                }
                end = ch.len_utf8();
            } else if ch == '_' || ch == '$' || ch.is_alphanumeric() {
                end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            return Err(self.err(format!(
                "unexpected character '{}'",
                rest.chars().next().unwrap_or('?')
            )));
        }
        self.cursor.pos += end;
        Ok(self.cursor.src[start..self.cursor.pos].to_owned())
    }

    fn parse_string(&mut self) -> Result<String, LoaderError> {
        let (_, raw) = self.scan_literal()?;
        rscue_parser::unquote_string(raw).map_err(|err| self.err(err.to_string()))
    }

    fn scan_literal(&mut self) -> Result<(bool, &'a str), LoaderError> {
        let start = self.cursor.pos;
        let hashes = self.cursor.take_hashes();
        let quote = match self.cursor.peek() {
            Some(q @ (b'"' | b'\'')) => q,
            _ => return Err(self.err("expected quote in string literal")),
        };
        let quotes = if self.cursor.take_delimiter(quote, 3, 0) {
            3
        } else {
            self.cursor.pos += 1;
            1
        };

        while let Some(b) = self.cursor.peek() {
            if b == quote && self.cursor.take_delimiter(quote, quotes, hashes) {
                return Ok((quote == b'\'', &self.cursor.src[start..self.cursor.pos]));
            }
            self.cursor.pos += 1;
            if b == b'\\' && self.cursor.count_hashes(self.cursor.pos) >= hashes {
                self.cursor.pos += hashes;
                if self.cursor.peek().is_some() {
                    self.cursor.pos += 1;
                }
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn skip_attr(&mut self) -> Result<(), LoaderError> {
        self.cursor.pos += 1; // '@'
        let _ = self.parse_ident()?;
        self.expect_byte(b'(')?;
        let mut depth = 1usize;
        while self.cursor.pos < self.cursor.bytes.len() && depth > 0 {
            match self.cursor.bytes[self.cursor.pos] {
                b'(' => {
                    depth += 1;
                    self.cursor.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    self.cursor.pos += 1;
                }
                b'"' | b'\'' | b'#' => {
                    let _ = self.scan_literal()?;
                }
                _ => self.cursor.pos += 1,
            }
        }
        Ok(())
    }

    fn skip_number(&mut self) {
        while let Some(&b) = self.cursor.bytes.get(self.cursor.pos) {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-') {
                self.cursor.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, want: u8) -> Result<(), LoaderError> {
        if self.cursor.peek() != Some(want) {
            return Err(self.err(format!("expected '{}'", want as char)));
        }
        self.cursor.pos += 1;
        Ok(())
    }

    fn skip_horizontal_ws(&mut self) {
        while let Some(&b) = self.cursor.bytes.get(self.cursor.pos) {
            if b == b' ' || b == b'\t' {
                self.cursor.pos += 1;
            } else {
                break;
            }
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
        assert_eq!(kmf.source.as_ref().unwrap().kind, "self");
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
        let def = mf.resolve_dep("example.com/lib/sub", None).unwrap().unwrap();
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
