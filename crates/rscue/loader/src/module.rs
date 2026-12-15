// Ported from cuelang.org/go v0.18.0 mod/module and cue/ast (Copyright The CUE Authors, Apache-2.0).

//! CUE module versions, path validation, and import path parsing.

use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::fmt::{self, Write as _};

use rscue_core::rawarg;

use crate::semver;

/// Keeps the highest version for a module, preserving the first version on ties.
pub(crate) fn merge_version<K: Ord>(
    entry: Entry<'_, K, String>,
    version: &str,
    compare: impl FnOnce(&str, &str) -> Ordering,
) {
    entry
        .and_modify(|old| {
            if compare(version, old).is_gt() {
                version.clone_into(old);
            }
        })
        .or_insert_with(|| version.to_owned());
}

/// Compares versions for MVS, where an unversioned root takes precedence.
pub(crate) fn compare_mvs_versions(
    left: &str,
    right: &str,
    compare: impl FnOnce(&str, &str) -> Ordering,
) -> Ordering {
    left.is_empty()
        .cmp(&right.is_empty())
        .then_with(|| compare(left, right))
}

/// Errors returned by the Go module package's version constructors and checks.
#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    /// A Go ModuleError.
    #[error(transparent)]
    Module(#[from] ModuleError),

    /// A Go InvalidVersionError.
    #[error(transparent)]
    InvalidVersion(#[from] InvalidVersionError),

    /// A Go InvalidPathError.
    #[error(transparent)]
    InvalidPath(#[from] InvalidPathError),

    /// A Go errors.New or fmt.Errorf without a typed wrapper.
    #[error("{0}")]
    Message(String),
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::Message(message.to_owned())
    }
}

/// Go's ModuleError, an error associated with a module.
#[derive(Clone, Debug, thiserror::Error)]
pub struct ModuleError {
    /// The path.
    pub path: String,
    /// The version.
    pub version: String,
    #[source]
    /// The err.
    pub err: Box<Error>,
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Error::InvalidVersion(err) = self.err.as_ref() {
            write!(
                f,
                "{}@{}: invalid version: {}",
                self.path, err.version, err.err
            )
        } else if self.version.is_empty() {
            write!(f, "module {}: {}", self.path, self.err)
        } else {
            write!(f, "{}@{}: {}", self.path, self.version, self.err)
        }
    }
}

/// Go's InvalidVersionError, an error associated with a version.
#[derive(Clone, Debug, thiserror::Error)]
#[error("version {} invalid: {err}", go_quote(.version.as_str(), '"'))]
pub struct InvalidVersionError {
    /// The version.
    pub version: String,
    #[source]
    /// The err.
    pub err: Box<Error>,
}

/// Go's InvalidPathError, an error associated with a module, import, or file path.
#[derive(Clone, Debug, thiserror::Error)]
#[error("malformed {kind} path {}: {err}", go_quote(.path.as_str(), '"'))]
pub struct InvalidPathError {
    /// The kind.
    pub kind: &'static str,
    /// The path.
    pub path: String,
    #[source]
    /// The err.
    pub err: Box<Error>,
}

impl InvalidPathError {
    fn new(kind: &'static str, path: &str, err: Error) -> Self {
        Self {
            kind,
            path: path.to_owned(),
            err: Box::new(err),
        }
    }
}

/// Ports Go's Check, validating a module path and its corresponding version.
///
/// # Errors
///
/// Returns an error if check fails.
pub fn check(path: &str, version: &str) -> Result<(), Error> {
    check_path(path)?;
    let err = if semver::is_valid(version) {
        let (_, major, _) = split_package_version(path);
        match check_path_major(version, major) {
            Ok(()) => return Ok(()),
            Err(err) => err,
        }
    } else {
        InvalidVersionError {
            version: version.to_owned(),
            err: Box::new("not a semantic version".into()),
        }
    };
    Err(ModuleError {
        path: path.to_owned(),
        version: String::new(),
        err: Box::new(err.into()),
    }
    .into())
}

/// Ports Go's CheckPath, accepting a module path with an optional major version.
///
/// # Errors
///
/// Returns an error if check path fails.
pub fn check_path(path: &str) -> Result<(), InvalidPathError> {
    if path == "local" {
        return Ok(());
    }
    let check = || {
        let (base, version, found) = split_package_version(path);
        if !semver::is_major(version) {
            return Err("path can contain major version only".into());
        }
        if version.len() > 128 {
            return Err(Error::Message(format!(
                "non-conforming version {}",
                go_quote(version, '"')
            )));
        }
        check_path_without_version(if found { base } else { path })
    };
    check().map_err(|err| InvalidPathError::new("module", path, err))
}

/// Ports Go's CheckPathWithoutVersion, validating a bare module path.
///
/// # Errors
///
/// Returns an error if check path without version fails.
pub fn check_path_without_version(path: &str) -> Result<(), Error> {
    if split_package_version(path).2 {
        return Err("module path inappropriately contains version".into());
    }
    validate_path(path, PathKind::Module)?;
    let domain = path.split('/').next().unwrap_or_default();
    if !domain.contains('.') {
        return Err("missing dot in first path element".into());
    }
    if domain.contains('_') {
        return Err("invalid char '_' in first path element".into());
    }
    if !path.split('/').all(is_oci_repository_component) {
        return Err("path does not conform to OCI repository name restrictions; see https://github.com/opencontainers/distribution-spec/blob/HEAD/spec.md#pulling-manifests".into());
    }
    Ok(())
}

/// Yields slash-separated path prefixes from longest to shortest.
pub(crate) fn path_ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(path), |path| {
        path.rsplit_once('/').map(|(parent, _)| parent)
    })
}

/// Ports Go's CheckImportPath, validating the path and its optional major version.
///
/// # Errors
///
/// Returns an error if check import path fails.
pub fn check_import_path(path: &str) -> Result<(), InvalidPathError> {
    let (base, version, qualifier) = split_import_components(path);
    let result = if qualifier.is_some_and(|q| q.contains('@')) {
        Err(
            "package qualifier must not contain a version; use path@version:qualifier syntax"
                .into(),
        )
    } else if !semver::is_major(version) {
        Err("import paths can only contain a major version specifier".into())
    } else {
        validate_path(base, PathKind::Import)
    };
    result.map_err(|err| InvalidPathError::new("import", path, err))
}

/// Ports Go's CheckFilePath, validating a slash-separated file path.
///
/// # Errors
///
/// Returns an error if check file path fails.
pub fn check_file_path(path: &str) -> Result<(), InvalidPathError> {
    validate_path(path, PathKind::File).map_err(|err| InvalidPathError::new("file", path, err))
}

/// Ports Go's CheckPathMajor, checking that the version matches a path's major version.
///
/// # Errors
///
/// Returns an error if check path major fails.
pub fn check_path_major(version: &str, path_major: &str) -> Result<(), InvalidVersionError> {
    let major = semver::major(version);
    if major == path_major {
        return Ok(());
    }
    Err(InvalidVersionError {
        version: version.to_owned(),
        err: Box::new(Error::Message(format!(
            "should be {path_major}, not {major}"
        ))),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Module,
    Import,
    File,
}

/// Ports Go's checkPath and preserves its error precedence.
fn validate_path(path: &str, kind: PathKind) -> Result<(), Error> {
    if rawarg::has_escaped_bytes(path) {
        return Err("invalid UTF-8".into());
    }
    if path.is_empty() {
        return Err("empty string".into());
    }
    if kind != PathKind::File && path.starts_with('-') {
        return Err("leading dash".into());
    }
    if path.contains("//") {
        return Err("double slash".into());
    }
    if path.ends_with('/') {
        return Err("trailing slash".into());
    }
    path.split('/')
        .try_for_each(|element| check_element(element, kind))
}

/// Ports Go's checkElem.
fn check_element(element: &str, kind: PathKind) -> Result<(), Error> {
    let punctuation = |ch: &char| matches!(ch, '.' | '_' | '-');
    if element.is_empty() {
        return Err("empty path element".into());
    }
    if element.bytes().all(|byte| byte == b'.') {
        return Err(Error::Message(format!(
            "invalid path element {}",
            go_quote(element, '"')
        )));
    }
    if kind == PathKind::Module {
        if let Some(first) = element.chars().next().filter(punctuation) {
            return Err(Error::Message(format!("leading '{first}' in path element")));
        }
        if let Some(last) = element.chars().next_back().filter(punctuation) {
            return Err(Error::Message(format!("trailing '{last}' in path element")));
        }
    } else if element.ends_with('.') {
        return Err("trailing dot in path element".into());
    }
    if let Some(ch) = element
        .chars()
        .find(|&ch| !valid_element_character(ch, kind))
    {
        let quoted = go_quote(ch.encode_utf8(&mut [0; 4]), '\'');
        return Err(Error::Message(format!("invalid char {quoted}")));
    }

    let (short, _) = element.split_once('.').unwrap_or((element, ""));
    if WINDOWS_NAMES
        .iter()
        .any(|name| short.eq_ignore_ascii_case(name))
    {
        return Err(Error::Message(format!(
            "{} disallowed as path element component on Windows",
            go_quote(short, '"')
        )));
    }
    if kind != PathKind::File
        && let Some((_, suffix)) = short.rsplit_once('~')
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("trailing tilde and digits in path element".into());
    }
    Ok(())
}

/// Ports Go's modPathOK, importPathOK, and fileNameOK.
fn valid_element_character(ch: char, kind: PathKind) -> bool {
    let module_char =
        ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '.' | '_');
    match kind {
        PathKind::Module => module_char,
        PathKind::Import => module_char || ch.is_ascii_uppercase() || matches!(ch, '+' | '~'),
        PathKind::File => {
            is_letter(ch) || ch.is_ascii_digit() || "!#$%&()+,-.=@[]^_{}~ ".contains(ch)
        }
    }
}

const WINDOWS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Matches one component of Go's basePathPat OCI repository expression.
fn is_oci_repository_component(mut component: &str) -> bool {
    loop {
        let rest = component.trim_start_matches(|ch: char| ch.is_ascii_alphanumeric());
        if rest == component {
            return false;
        }
        if rest.is_empty() {
            return true;
        }
        component = if let Some(next) = rest
            .strip_prefix("__")
            .or_else(|| rest.strip_prefix(['.', '_']))
        {
            next
        } else if rest.starts_with('-') {
            rest.trim_start_matches('-')
        } else {
            return false;
        };
    }
}

/// Ports Go's SplitPackageVersion, splitting at the first `@`.
///
/// A trailing `@` returns the prefix and an empty version with the flag set to false.
#[must_use]
pub fn split_package_version(path: &str) -> (&str, &str, bool) {
    let (prefix, version) = path.split_once('@').unwrap_or((path, ""));
    (prefix, version, !version.is_empty())
}

fn split_import_components(raw: &str) -> (&str, &str, Option<&str>) {
    let (path, qualifier) = match raw.rfind(['/', ':']) {
        Some(i) if raw[i..].starts_with(':') => {
            let path = if i == 0 { "." } else { &raw[..i] };
            (path, Some(&raw[i + 1..]))
        }
        _ => (raw, None),
    };
    let (base, version, found) = split_package_version(path);
    (if found { base } else { path }, version, qualifier)
}

/// Ports Go's ImportPath, holding the components of a parsed import path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportPath<'a> {
    /// Base path with the version and qualifier removed.
    pub path: &'a str,
    /// Version suffix, or an empty string.
    pub version: &'a str,
    /// Explicit or implied package qualifier, or an empty string.
    pub qualifier: &'a str,
    /// Whether the original import path explicitly specified a qualifier.
    pub explicit_qualifier: bool,
}

/// Ports Go's ParseImportPath, splitting an import path without validating it.
#[must_use]
pub fn parse_import_path(raw: &str) -> ImportPath<'_> {
    let (path, version, qualifier) = split_import_components(raw);
    ImportPath {
        path,
        version,
        qualifier: qualifier.unwrap_or_else(|| implied_qualifier(path)),
        explicit_qualifier: qualifier.is_some(),
    }
}

impl ImportPath<'_> {
    /// Returns whether the version suffix makes a CLI argument a package target.
    #[must_use]
    pub fn has_target_version(&self) -> bool {
        !self.version.is_empty() && !self.version.contains('/')
    }

    /// Ports Go's ImportPath.Canonical, using the implied qualifier where appropriate.
    #[must_use]
    pub fn canonical(mut self) -> Self {
        let implied = implied_qualifier(self.path);
        if implied.is_empty() {
            self.explicit_qualifier = !self.qualifier.is_empty();
        } else if self.qualifier == implied {
            self.explicit_qualifier = false;
        } else if self.qualifier.is_empty() && !self.explicit_qualifier {
            self.qualifier = implied;
        } else {
            self.explicit_qualifier = true;
        }
        self
    }

    /// Ports Go's ImportPath.Unqualified, clearing the package qualifier.
    #[must_use]
    pub fn unqualified(self) -> Self {
        Self {
            qualifier: "",
            explicit_qualifier: false,
            ..self
        }
    }
}

/// Ports Go's ImportPath.String.
impl fmt::Display for ImportPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.path)?;
        if !self.version.is_empty() {
            write!(f, "@{}", self.version)?;
        }
        if self.explicit_qualifier
            || (!self.qualifier.is_empty() && self.qualifier != implied_qualifier(self.path))
        {
            write!(f, ":{}", self.qualifier)?;
        }
        Ok(())
    }
}

/// Ports Go's impliedQualifier and the applicable CUE identifier rules.
fn implied_qualifier(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or_default();
    if matches!(name, "" | "_") || name.starts_with('#') {
        return "";
    }
    let body = name.strip_prefix('_').unwrap_or(name);
    let (body, allow_digit) = match body.strip_prefix('#') {
        Some(definition) => (definition, false),
        None => (body, name.starts_with('_')),
    };
    if (allow_digit || !body.chars().next().is_some_and(is_digit))
        && body
            .chars()
            .all(|ch| is_letter(ch) || is_digit(ch) || matches!(ch, '_' | '$'))
    {
        name
    } else {
        ""
    }
}

/// Ports Go's Version, a module path and its version in unescaped form.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Version {
    path: String,
    version: String,
}

impl Version {
    /// Ports Go's Version.Path, which includes the major version suffix.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Ports Go's Version.BasePath, which omits the major version suffix.
    #[must_use]
    pub fn base_path(&self) -> &str {
        if self.is_local() {
            return self.path();
        }
        let (base, _, found) = split_package_version(self.path());
        assert!(
            found,
            "broken invariant: failed to split version in {}",
            go_quote(self.path(), '"')
        );
        base
    }

    /// Ports Go's Version.Version, returning the stored version.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Ports Go's Version.IsValid, reporting whether the path is nonempty.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.path.is_empty()
    }

    /// Ports Go's Version.IsCanonical, reporting whether the version is a canonical SemVer.
    #[must_use]
    pub fn is_canonical(&self) -> bool {
        self.is_valid() && !matches!(self.version(), "" | "none")
    }

    /// Ports Go's Version.IsLocal, identifying the special module `local`.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.path == "local"
    }

    /// Ports Go's Version.Compare, ordering by path, SemVer, then an optional file suffix.
    #[must_use]
    pub fn compare(&self, other: &Self) -> Ordering {
        self.path.cmp(&other.path).then_with(|| {
            let (left, left_file) = self.version.split_once('/').unwrap_or((self.version(), ""));
            let (right, right_file) = other
                .version
                .split_once('/')
                .unwrap_or((other.version(), ""));
            semver::compare(left, right).then_with(|| left_file.cmp(right_file))
        })
    }
}

/// Ports Go's Version.String, using the base path when the version is nonempty.
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.version.is_empty() {
            f.write_str(self.path())
        } else {
            write!(f, "{}@{}", self.base_path(), self.version)
        }
    }
}

/// Ports Go's ParseVersion, parsing a path with a canonical SemVer suffix.
///
/// # Errors
///
/// Returns an error if parse version fails.
pub fn parse_version(input: &str) -> Result<Version, Error> {
    let (base, version, found) = split_package_version(input);
    if !found {
        return Err(Error::Message(format!(
            "invalid module path@version {}",
            go_quote(input, '"')
        )));
    }
    if semver::canonical(version) != version {
        return Err(Error::Message(format!(
            "module version in {} is not canonical",
            go_quote(input, '"')
        )));
    }
    Ok(Version {
        path: format!("{base}@{}", semver::major(version)),
        version: version.to_owned(),
    })
}

/// Ports Go's NewVersion, validating a path and version and filling in the major suffix.
///
/// # Errors
///
/// Returns an error if new version fails.
pub fn new_version(path: &str, version: &str) -> Result<Version, Error> {
    let (base, path_major, has_major) = split_package_version(path);
    let path = if path == "local" {
        if !version.is_empty() {
            return Err("module 'local' cannot have version".into());
        }
        path.to_owned()
    } else if matches!(version, "" | "none") {
        if !has_major {
            return Err(Error::Message(format!(
                "path {} has no major version",
                go_quote(path, '"')
            )));
        }
        if base == "local" {
            return Err("module 'local' cannot have version".into());
        }
        path.to_owned()
    } else {
        let reason = if !semver::is_valid(version) {
            Some("not well formed")
        } else if semver::canonical(version) != version {
            Some("not canonical")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Error::Message(format!(
                "version {} (of module {}) is {reason}",
                go_quote(version, '"'),
                go_quote(path, '"')
            )));
        }
        let major = semver::major(version);
        if has_major {
            if major != path_major {
                return Err(Error::Message(format!(
                    "mismatched major version suffix in {} (version {version})",
                    go_quote(path, '"')
                )));
            }
            path.to_owned()
        } else {
            format!("{path}@{major}")
        }
    };
    if version.is_empty() {
        check_path(&path)?;
    } else {
        check(&path, version)?;
    }
    Ok(Version {
        path,
        version: version.to_owned(),
    })
}

/// Formats a Go %q string (double quotes) or rune (single quotes).
pub fn go_quote(value: &str, quote: char) -> String {
    let mut result = String::with_capacity(value.len() + 2);
    result.push(quote);
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\0'
            && let Some(byte) = chars.peek().copied().and_then(rawarg::escaped_byte)
        {
            chars.next();
            let _ = write!(result, "\\x{byte:02x}");
            continue;
        }
        match ch {
            ch if ch == quote || ch == '\\' => {
                result.push('\\');
                result.push(ch);
            }
            '\x07' => result.push_str(r"\a"),
            '\x08' => result.push_str(r"\b"),
            '\x0c' => result.push_str(r"\f"),
            '\n' => result.push_str(r"\n"),
            '\r' => result.push_str(r"\r"),
            '\t' => result.push_str(r"\t"),
            '\x0b' => result.push_str(r"\v"),
            ' '..='~' => result.push(ch),
            ch if ch.is_ascii() => {
                let _ = write!(result, "\\x{:02x}", u32::from(ch));
            }
            ch if go_is_print(ch) => result.push(ch),
            ch if u32::from(ch) <= 0xffff => {
                let _ = write!(result, "\\u{:04x}", u32::from(ch));
            }
            ch => {
                let _ = write!(result, "\\U{:08x}", u32::from(ch));
            }
        }
    }
    result.push(quote);
    result
}

/// Go's strconv.IsPrint character predicate used when quoting CUE literals.
pub(crate) fn go_is_print(ch: char) -> bool {
    (' '..='~').contains(&ch) || in_unicode_ranges(ch, PRINTABLE)
}

fn is_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic() || in_unicode_ranges(ch, LETTERS)
}

fn is_digit(ch: char) -> bool {
    ch.is_ascii_digit() || in_unicode_ranges(ch, DECIMAL_DIGITS)
}

fn in_unicode_ranges(ch: char, boundaries: &[u32]) -> bool {
    // Every pair is an inclusive start and exclusive end.
    boundaries.partition_point(|&boundary| boundary <= ch as u32) % 2 == 1
}

// Non-ASCII Unicode 17.0.0 range boundaries from Go's unicode and strconv
// tables, matching the Go toolchain used by the CUE v0.18.0 oracle.
#[rustfmt::skip]
const LETTERS: &[u32] = &[
    0x00aa, 0x00ab, 0x00b5, 0x00b6, 0x00ba, 0x00bb, 0x00c0, 0x00d7, 0x00d8, 0x00f7,
    0x00f8, 0x02c2, 0x02c6, 0x02d2, 0x02e0, 0x02e5, 0x02ec, 0x02ed, 0x02ee, 0x02ef,
    0x0370, 0x0375, 0x0376, 0x0378, 0x037a, 0x037e, 0x037f, 0x0380, 0x0386, 0x0387,
    0x0388, 0x038b, 0x038c, 0x038d, 0x038e, 0x03a2, 0x03a3, 0x03f6, 0x03f7, 0x0482,
    0x048a, 0x0530, 0x0531, 0x0557, 0x0559, 0x055a, 0x0560, 0x0589, 0x05d0, 0x05eb,
    0x05ef, 0x05f3, 0x0620, 0x064b, 0x066e, 0x0670, 0x0671, 0x06d4, 0x06d5, 0x06d6,
    0x06e5, 0x06e7, 0x06ee, 0x06f0, 0x06fa, 0x06fd, 0x06ff, 0x0700, 0x0710, 0x0711,
    0x0712, 0x0730, 0x074d, 0x07a6, 0x07b1, 0x07b2, 0x07ca, 0x07eb, 0x07f4, 0x07f6,
    0x07fa, 0x07fb, 0x0800, 0x0816, 0x081a, 0x081b, 0x0824, 0x0825, 0x0828, 0x0829,
    0x0840, 0x0859, 0x0860, 0x086b, 0x0870, 0x0888, 0x0889, 0x0890, 0x08a0, 0x08ca,
    0x0904, 0x093a, 0x093d, 0x093e, 0x0950, 0x0951, 0x0958, 0x0962, 0x0971, 0x0981,
    0x0985, 0x098d, 0x098f, 0x0991, 0x0993, 0x09a9, 0x09aa, 0x09b1, 0x09b2, 0x09b3,
    0x09b6, 0x09ba, 0x09bd, 0x09be, 0x09ce, 0x09cf, 0x09dc, 0x09de, 0x09df, 0x09e2,
    0x09f0, 0x09f2, 0x09fc, 0x09fd, 0x0a05, 0x0a0b, 0x0a0f, 0x0a11, 0x0a13, 0x0a29,
    0x0a2a, 0x0a31, 0x0a32, 0x0a34, 0x0a35, 0x0a37, 0x0a38, 0x0a3a, 0x0a59, 0x0a5d,
    0x0a5e, 0x0a5f, 0x0a72, 0x0a75, 0x0a85, 0x0a8e, 0x0a8f, 0x0a92, 0x0a93, 0x0aa9,
    0x0aaa, 0x0ab1, 0x0ab2, 0x0ab4, 0x0ab5, 0x0aba, 0x0abd, 0x0abe, 0x0ad0, 0x0ad1,
    0x0ae0, 0x0ae2, 0x0af9, 0x0afa, 0x0b05, 0x0b0d, 0x0b0f, 0x0b11, 0x0b13, 0x0b29,
    0x0b2a, 0x0b31, 0x0b32, 0x0b34, 0x0b35, 0x0b3a, 0x0b3d, 0x0b3e, 0x0b5c, 0x0b5e,
    0x0b5f, 0x0b62, 0x0b71, 0x0b72, 0x0b83, 0x0b84, 0x0b85, 0x0b8b, 0x0b8e, 0x0b91,
    0x0b92, 0x0b96, 0x0b99, 0x0b9b, 0x0b9c, 0x0b9d, 0x0b9e, 0x0ba0, 0x0ba3, 0x0ba5,
    0x0ba8, 0x0bab, 0x0bae, 0x0bba, 0x0bd0, 0x0bd1, 0x0c05, 0x0c0d, 0x0c0e, 0x0c11,
    0x0c12, 0x0c29, 0x0c2a, 0x0c3a, 0x0c3d, 0x0c3e, 0x0c58, 0x0c5b, 0x0c5c, 0x0c5e,
    0x0c60, 0x0c62, 0x0c80, 0x0c81, 0x0c85, 0x0c8d, 0x0c8e, 0x0c91, 0x0c92, 0x0ca9,
    0x0caa, 0x0cb4, 0x0cb5, 0x0cba, 0x0cbd, 0x0cbe, 0x0cdc, 0x0cdf, 0x0ce0, 0x0ce2,
    0x0cf1, 0x0cf3, 0x0d04, 0x0d0d, 0x0d0e, 0x0d11, 0x0d12, 0x0d3b, 0x0d3d, 0x0d3e,
    0x0d4e, 0x0d4f, 0x0d54, 0x0d57, 0x0d5f, 0x0d62, 0x0d7a, 0x0d80, 0x0d85, 0x0d97,
    0x0d9a, 0x0db2, 0x0db3, 0x0dbc, 0x0dbd, 0x0dbe, 0x0dc0, 0x0dc7, 0x0e01, 0x0e31,
    0x0e32, 0x0e34, 0x0e40, 0x0e47, 0x0e81, 0x0e83, 0x0e84, 0x0e85, 0x0e86, 0x0e8b,
    0x0e8c, 0x0ea4, 0x0ea5, 0x0ea6, 0x0ea7, 0x0eb1, 0x0eb2, 0x0eb4, 0x0ebd, 0x0ebe,
    0x0ec0, 0x0ec5, 0x0ec6, 0x0ec7, 0x0edc, 0x0ee0, 0x0f00, 0x0f01, 0x0f40, 0x0f48,
    0x0f49, 0x0f6d, 0x0f88, 0x0f8d, 0x1000, 0x102b, 0x103f, 0x1040, 0x1050, 0x1056,
    0x105a, 0x105e, 0x1061, 0x1062, 0x1065, 0x1067, 0x106e, 0x1071, 0x1075, 0x1082,
    0x108e, 0x108f, 0x10a0, 0x10c6, 0x10c7, 0x10c8, 0x10cd, 0x10ce, 0x10d0, 0x10fb,
    0x10fc, 0x1249, 0x124a, 0x124e, 0x1250, 0x1257, 0x1258, 0x1259, 0x125a, 0x125e,
    0x1260, 0x1289, 0x128a, 0x128e, 0x1290, 0x12b1, 0x12b2, 0x12b6, 0x12b8, 0x12bf,
    0x12c0, 0x12c1, 0x12c2, 0x12c6, 0x12c8, 0x12d7, 0x12d8, 0x1311, 0x1312, 0x1316,
    0x1318, 0x135b, 0x1380, 0x1390, 0x13a0, 0x13f6, 0x13f8, 0x13fe, 0x1401, 0x166d,
    0x166f, 0x1680, 0x1681, 0x169b, 0x16a0, 0x16eb, 0x16f1, 0x16f9, 0x1700, 0x1712,
    0x171f, 0x1732, 0x1740, 0x1752, 0x1760, 0x176d, 0x176e, 0x1771, 0x1780, 0x17b4,
    0x17d7, 0x17d8, 0x17dc, 0x17dd, 0x1820, 0x1879, 0x1880, 0x1885, 0x1887, 0x18a9,
    0x18aa, 0x18ab, 0x18b0, 0x18f6, 0x1900, 0x191f, 0x1950, 0x196e, 0x1970, 0x1975,
    0x1980, 0x19ac, 0x19b0, 0x19ca, 0x1a00, 0x1a17, 0x1a20, 0x1a55, 0x1aa7, 0x1aa8,
    0x1b05, 0x1b34, 0x1b45, 0x1b4d, 0x1b83, 0x1ba1, 0x1bae, 0x1bb0, 0x1bba, 0x1be6,
    0x1c00, 0x1c24, 0x1c4d, 0x1c50, 0x1c5a, 0x1c7e, 0x1c80, 0x1c8b, 0x1c90, 0x1cbb,
    0x1cbd, 0x1cc0, 0x1ce9, 0x1ced, 0x1cee, 0x1cf4, 0x1cf5, 0x1cf7, 0x1cfa, 0x1cfb,
    0x1d00, 0x1dc0, 0x1e00, 0x1f16, 0x1f18, 0x1f1e, 0x1f20, 0x1f46, 0x1f48, 0x1f4e,
    0x1f50, 0x1f58, 0x1f59, 0x1f5a, 0x1f5b, 0x1f5c, 0x1f5d, 0x1f5e, 0x1f5f, 0x1f7e,
    0x1f80, 0x1fb5, 0x1fb6, 0x1fbd, 0x1fbe, 0x1fbf, 0x1fc2, 0x1fc5, 0x1fc6, 0x1fcd,
    0x1fd0, 0x1fd4, 0x1fd6, 0x1fdc, 0x1fe0, 0x1fed, 0x1ff2, 0x1ff5, 0x1ff6, 0x1ffd,
    0x2071, 0x2072, 0x207f, 0x2080, 0x2090, 0x209d, 0x2102, 0x2103, 0x2107, 0x2108,
    0x210a, 0x2114, 0x2115, 0x2116, 0x2119, 0x211e, 0x2124, 0x2125, 0x2126, 0x2127,
    0x2128, 0x2129, 0x212a, 0x212e, 0x212f, 0x213a, 0x213c, 0x2140, 0x2145, 0x214a,
    0x214e, 0x214f, 0x2183, 0x2185, 0x2c00, 0x2ce5, 0x2ceb, 0x2cef, 0x2cf2, 0x2cf4,
    0x2d00, 0x2d26, 0x2d27, 0x2d28, 0x2d2d, 0x2d2e, 0x2d30, 0x2d68, 0x2d6f, 0x2d70,
    0x2d80, 0x2d97, 0x2da0, 0x2da7, 0x2da8, 0x2daf, 0x2db0, 0x2db7, 0x2db8, 0x2dbf,
    0x2dc0, 0x2dc7, 0x2dc8, 0x2dcf, 0x2dd0, 0x2dd7, 0x2dd8, 0x2ddf, 0x2e2f, 0x2e30,
    0x3005, 0x3007, 0x3031, 0x3036, 0x303b, 0x303d, 0x3041, 0x3097, 0x309d, 0x30a0,
    0x30a1, 0x30fb, 0x30fc, 0x3100, 0x3105, 0x3130, 0x3131, 0x318f, 0x31a0, 0x31c0,
    0x31f0, 0x3200, 0x3400, 0x4dc0, 0x4e00, 0xa48d, 0xa4d0, 0xa4fe, 0xa500, 0xa60d,
    0xa610, 0xa620, 0xa62a, 0xa62c, 0xa640, 0xa66f, 0xa67f, 0xa69e, 0xa6a0, 0xa6e6,
    0xa717, 0xa720, 0xa722, 0xa789, 0xa78b, 0xa7dd, 0xa7f1, 0xa802, 0xa803, 0xa806,
    0xa807, 0xa80b, 0xa80c, 0xa823, 0xa840, 0xa874, 0xa882, 0xa8b4, 0xa8f2, 0xa8f8,
    0xa8fb, 0xa8fc, 0xa8fd, 0xa8ff, 0xa90a, 0xa926, 0xa930, 0xa947, 0xa960, 0xa97d,
    0xa984, 0xa9b3, 0xa9cf, 0xa9d0, 0xa9e0, 0xa9e5, 0xa9e6, 0xa9f0, 0xa9fa, 0xa9ff,
    0xaa00, 0xaa29, 0xaa40, 0xaa43, 0xaa44, 0xaa4c, 0xaa60, 0xaa77, 0xaa7a, 0xaa7b,
    0xaa7e, 0xaab0, 0xaab1, 0xaab2, 0xaab5, 0xaab7, 0xaab9, 0xaabe, 0xaac0, 0xaac1,
    0xaac2, 0xaac3, 0xaadb, 0xaade, 0xaae0, 0xaaeb, 0xaaf2, 0xaaf5, 0xab01, 0xab07,
    0xab09, 0xab0f, 0xab11, 0xab17, 0xab20, 0xab27, 0xab28, 0xab2f, 0xab30, 0xab5b,
    0xab5c, 0xab6a, 0xab70, 0xabe3, 0xac00, 0xd7a4, 0xd7b0, 0xd7c7, 0xd7cb, 0xd7fc,
    0xf900, 0xfa6e, 0xfa70, 0xfada, 0xfb00, 0xfb07, 0xfb13, 0xfb18, 0xfb1d, 0xfb1e,
    0xfb1f, 0xfb29, 0xfb2a, 0xfb37, 0xfb38, 0xfb3d, 0xfb3e, 0xfb3f, 0xfb40, 0xfb42,
    0xfb43, 0xfb45, 0xfb46, 0xfbb2, 0xfbd3, 0xfd3e, 0xfd50, 0xfd90, 0xfd92, 0xfdc8,
    0xfdf0, 0xfdfc, 0xfe70, 0xfe75, 0xfe76, 0xfefd, 0xff21, 0xff3b, 0xff41, 0xff5b,
    0xff66, 0xffbf, 0xffc2, 0xffc8, 0xffca, 0xffd0, 0xffd2, 0xffd8, 0xffda, 0xffdd,
    0x10000, 0x1000c, 0x1000d, 0x10027, 0x10028, 0x1003b, 0x1003c, 0x1003e, 0x1003f, 0x1004e,
    0x10050, 0x1005e, 0x10080, 0x100fb, 0x10280, 0x1029d, 0x102a0, 0x102d1, 0x10300, 0x10320,
    0x1032d, 0x10341, 0x10342, 0x1034a, 0x10350, 0x10376, 0x10380, 0x1039e, 0x103a0, 0x103c4,
    0x103c8, 0x103d0, 0x10400, 0x1049e, 0x104b0, 0x104d4, 0x104d8, 0x104fc, 0x10500, 0x10528,
    0x10530, 0x10564, 0x10570, 0x1057b, 0x1057c, 0x1058b, 0x1058c, 0x10593, 0x10594, 0x10596,
    0x10597, 0x105a2, 0x105a3, 0x105b2, 0x105b3, 0x105ba, 0x105bb, 0x105bd, 0x105c0, 0x105f4,
    0x10600, 0x10737, 0x10740, 0x10756, 0x10760, 0x10768, 0x10780, 0x10786, 0x10787, 0x107b1,
    0x107b2, 0x107bb, 0x10800, 0x10806, 0x10808, 0x10809, 0x1080a, 0x10836, 0x10837, 0x10839,
    0x1083c, 0x1083d, 0x1083f, 0x10856, 0x10860, 0x10877, 0x10880, 0x1089f, 0x108e0, 0x108f3,
    0x108f4, 0x108f6, 0x10900, 0x10916, 0x10920, 0x1093a, 0x10940, 0x1095a, 0x10980, 0x109b8,
    0x109be, 0x109c0, 0x10a00, 0x10a01, 0x10a10, 0x10a14, 0x10a15, 0x10a18, 0x10a19, 0x10a36,
    0x10a60, 0x10a7d, 0x10a80, 0x10a9d, 0x10ac0, 0x10ac8, 0x10ac9, 0x10ae5, 0x10b00, 0x10b36,
    0x10b40, 0x10b56, 0x10b60, 0x10b73, 0x10b80, 0x10b92, 0x10c00, 0x10c49, 0x10c80, 0x10cb3,
    0x10cc0, 0x10cf3, 0x10d00, 0x10d24, 0x10d4a, 0x10d66, 0x10d6f, 0x10d86, 0x10e80, 0x10eaa,
    0x10eb0, 0x10eb2, 0x10ec2, 0x10ec8, 0x10f00, 0x10f1d, 0x10f27, 0x10f28, 0x10f30, 0x10f46,
    0x10f70, 0x10f82, 0x10fb0, 0x10fc5, 0x10fe0, 0x10ff7, 0x11003, 0x11038, 0x11071, 0x11073,
    0x11075, 0x11076, 0x11083, 0x110b0, 0x110d0, 0x110e9, 0x11103, 0x11127, 0x11144, 0x11145,
    0x11147, 0x11148, 0x11150, 0x11173, 0x11176, 0x11177, 0x11183, 0x111b3, 0x111c1, 0x111c5,
    0x111da, 0x111db, 0x111dc, 0x111dd, 0x11200, 0x11212, 0x11213, 0x1122c, 0x1123f, 0x11241,
    0x11280, 0x11287, 0x11288, 0x11289, 0x1128a, 0x1128e, 0x1128f, 0x1129e, 0x1129f, 0x112a9,
    0x112b0, 0x112df, 0x11305, 0x1130d, 0x1130f, 0x11311, 0x11313, 0x11329, 0x1132a, 0x11331,
    0x11332, 0x11334, 0x11335, 0x1133a, 0x1133d, 0x1133e, 0x11350, 0x11351, 0x1135d, 0x11362,
    0x11380, 0x1138a, 0x1138b, 0x1138c, 0x1138e, 0x1138f, 0x11390, 0x113b6, 0x113b7, 0x113b8,
    0x113d1, 0x113d2, 0x113d3, 0x113d4, 0x11400, 0x11435, 0x11447, 0x1144b, 0x1145f, 0x11462,
    0x11480, 0x114b0, 0x114c4, 0x114c6, 0x114c7, 0x114c8, 0x11580, 0x115af, 0x115d8, 0x115dc,
    0x11600, 0x11630, 0x11644, 0x11645, 0x11680, 0x116ab, 0x116b8, 0x116b9, 0x11700, 0x1171b,
    0x11740, 0x11747, 0x11800, 0x1182c, 0x118a0, 0x118e0, 0x118ff, 0x11907, 0x11909, 0x1190a,
    0x1190c, 0x11914, 0x11915, 0x11917, 0x11918, 0x11930, 0x1193f, 0x11940, 0x11941, 0x11942,
    0x119a0, 0x119a8, 0x119aa, 0x119d1, 0x119e1, 0x119e2, 0x119e3, 0x119e4, 0x11a00, 0x11a01,
    0x11a0b, 0x11a33, 0x11a3a, 0x11a3b, 0x11a50, 0x11a51, 0x11a5c, 0x11a8a, 0x11a9d, 0x11a9e,
    0x11ab0, 0x11af9, 0x11bc0, 0x11be1, 0x11c00, 0x11c09, 0x11c0a, 0x11c2f, 0x11c40, 0x11c41,
    0x11c72, 0x11c90, 0x11d00, 0x11d07, 0x11d08, 0x11d0a, 0x11d0b, 0x11d31, 0x11d46, 0x11d47,
    0x11d60, 0x11d66, 0x11d67, 0x11d69, 0x11d6a, 0x11d8a, 0x11d98, 0x11d99, 0x11db0, 0x11ddc,
    0x11ee0, 0x11ef3, 0x11f02, 0x11f03, 0x11f04, 0x11f11, 0x11f12, 0x11f34, 0x11fb0, 0x11fb1,
    0x12000, 0x1239a, 0x12480, 0x12544, 0x12f90, 0x12ff1, 0x13000, 0x13430, 0x13441, 0x13447,
    0x13460, 0x143fb, 0x14400, 0x14647, 0x16100, 0x1611e, 0x16800, 0x16a39, 0x16a40, 0x16a5f,
    0x16a70, 0x16abf, 0x16ad0, 0x16aee, 0x16b00, 0x16b30, 0x16b40, 0x16b44, 0x16b63, 0x16b78,
    0x16b7d, 0x16b90, 0x16d40, 0x16d6d, 0x16e40, 0x16e80, 0x16ea0, 0x16eb9, 0x16ebb, 0x16ed4,
    0x16f00, 0x16f4b, 0x16f50, 0x16f51, 0x16f93, 0x16fa0, 0x16fe0, 0x16fe2, 0x16fe3, 0x16fe4,
    0x16ff2, 0x16ff4, 0x17000, 0x18cd6, 0x18cff, 0x18d1f, 0x18d80, 0x18df3, 0x1aff0, 0x1aff4,
    0x1aff5, 0x1affc, 0x1affd, 0x1afff, 0x1b000, 0x1b123, 0x1b132, 0x1b133, 0x1b150, 0x1b153,
    0x1b155, 0x1b156, 0x1b164, 0x1b168, 0x1b170, 0x1b2fc, 0x1bc00, 0x1bc6b, 0x1bc70, 0x1bc7d,
    0x1bc80, 0x1bc89, 0x1bc90, 0x1bc9a, 0x1d400, 0x1d455, 0x1d456, 0x1d49d, 0x1d49e, 0x1d4a0,
    0x1d4a2, 0x1d4a3, 0x1d4a5, 0x1d4a7, 0x1d4a9, 0x1d4ad, 0x1d4ae, 0x1d4ba, 0x1d4bb, 0x1d4bc,
    0x1d4bd, 0x1d4c4, 0x1d4c5, 0x1d506, 0x1d507, 0x1d50b, 0x1d50d, 0x1d515, 0x1d516, 0x1d51d,
    0x1d51e, 0x1d53a, 0x1d53b, 0x1d53f, 0x1d540, 0x1d545, 0x1d546, 0x1d547, 0x1d54a, 0x1d551,
    0x1d552, 0x1d6a6, 0x1d6a8, 0x1d6c1, 0x1d6c2, 0x1d6db, 0x1d6dc, 0x1d6fb, 0x1d6fc, 0x1d715,
    0x1d716, 0x1d735, 0x1d736, 0x1d74f, 0x1d750, 0x1d76f, 0x1d770, 0x1d789, 0x1d78a, 0x1d7a9,
    0x1d7aa, 0x1d7c3, 0x1d7c4, 0x1d7cc, 0x1df00, 0x1df1f, 0x1df25, 0x1df2b, 0x1e030, 0x1e06e,
    0x1e100, 0x1e12d, 0x1e137, 0x1e13e, 0x1e14e, 0x1e14f, 0x1e290, 0x1e2ae, 0x1e2c0, 0x1e2ec,
    0x1e4d0, 0x1e4ec, 0x1e5d0, 0x1e5ee, 0x1e5f0, 0x1e5f1, 0x1e6c0, 0x1e6df, 0x1e6e0, 0x1e6e3,
    0x1e6e4, 0x1e6e6, 0x1e6e7, 0x1e6ee, 0x1e6f0, 0x1e6f5, 0x1e6fe, 0x1e700, 0x1e7e0, 0x1e7e7,
    0x1e7e8, 0x1e7ec, 0x1e7ed, 0x1e7ef, 0x1e7f0, 0x1e7ff, 0x1e800, 0x1e8c5, 0x1e900, 0x1e944,
    0x1e94b, 0x1e94c, 0x1ee00, 0x1ee04, 0x1ee05, 0x1ee20, 0x1ee21, 0x1ee23, 0x1ee24, 0x1ee25,
    0x1ee27, 0x1ee28, 0x1ee29, 0x1ee33, 0x1ee34, 0x1ee38, 0x1ee39, 0x1ee3a, 0x1ee3b, 0x1ee3c,
    0x1ee42, 0x1ee43, 0x1ee47, 0x1ee48, 0x1ee49, 0x1ee4a, 0x1ee4b, 0x1ee4c, 0x1ee4d, 0x1ee50,
    0x1ee51, 0x1ee53, 0x1ee54, 0x1ee55, 0x1ee57, 0x1ee58, 0x1ee59, 0x1ee5a, 0x1ee5b, 0x1ee5c,
    0x1ee5d, 0x1ee5e, 0x1ee5f, 0x1ee60, 0x1ee61, 0x1ee63, 0x1ee64, 0x1ee65, 0x1ee67, 0x1ee6b,
    0x1ee6c, 0x1ee73, 0x1ee74, 0x1ee78, 0x1ee79, 0x1ee7d, 0x1ee7e, 0x1ee7f, 0x1ee80, 0x1ee8a,
    0x1ee8b, 0x1ee9c, 0x1eea1, 0x1eea4, 0x1eea5, 0x1eeaa, 0x1eeab, 0x1eebc, 0x20000, 0x2a6e0,
    0x2a700, 0x2b81e, 0x2b820, 0x2ceae, 0x2ceb0, 0x2ebe1, 0x2ebf0, 0x2ee5e, 0x2f800, 0x2fa1e,
    0x30000, 0x3134b, 0x31350, 0x3347a, 
];

#[rustfmt::skip]
const DECIMAL_DIGITS: &[u32] = &[
    0x0660, 0x066a, 0x06f0, 0x06fa, 0x07c0, 0x07ca, 0x0966, 0x0970, 0x09e6, 0x09f0,
    0x0a66, 0x0a70, 0x0ae6, 0x0af0, 0x0b66, 0x0b70, 0x0be6, 0x0bf0, 0x0c66, 0x0c70,
    0x0ce6, 0x0cf0, 0x0d66, 0x0d70, 0x0de6, 0x0df0, 0x0e50, 0x0e5a, 0x0ed0, 0x0eda,
    0x0f20, 0x0f2a, 0x1040, 0x104a, 0x1090, 0x109a, 0x17e0, 0x17ea, 0x1810, 0x181a,
    0x1946, 0x1950, 0x19d0, 0x19da, 0x1a80, 0x1a8a, 0x1a90, 0x1a9a, 0x1b50, 0x1b5a,
    0x1bb0, 0x1bba, 0x1c40, 0x1c4a, 0x1c50, 0x1c5a, 0xa620, 0xa62a, 0xa8d0, 0xa8da,
    0xa900, 0xa90a, 0xa9d0, 0xa9da, 0xa9f0, 0xa9fa, 0xaa50, 0xaa5a, 0xabf0, 0xabfa,
    0xff10, 0xff1a, 0x104a0, 0x104aa, 0x10d30, 0x10d3a, 0x10d40, 0x10d4a, 0x11066, 0x11070,
    0x110f0, 0x110fa, 0x11136, 0x11140, 0x111d0, 0x111da, 0x112f0, 0x112fa, 0x11450, 0x1145a,
    0x114d0, 0x114da, 0x11650, 0x1165a, 0x116c0, 0x116ca, 0x116d0, 0x116e4, 0x11730, 0x1173a,
    0x118e0, 0x118ea, 0x11950, 0x1195a, 0x11bf0, 0x11bfa, 0x11c50, 0x11c5a, 0x11d50, 0x11d5a,
    0x11da0, 0x11daa, 0x11de0, 0x11dea, 0x11f50, 0x11f5a, 0x16130, 0x1613a, 0x16a60, 0x16a6a,
    0x16ac0, 0x16aca, 0x16b50, 0x16b5a, 0x16d70, 0x16d7a, 0x1ccf0, 0x1ccfa, 0x1d7ce, 0x1d800,
    0x1e140, 0x1e14a, 0x1e2f0, 0x1e2fa, 0x1e4f0, 0x1e4fa, 0x1e5f1, 0x1e5fb, 0x1e950, 0x1e95a,
    0x1fbf0, 0x1fbfa, 
];

#[rustfmt::skip]
const PRINTABLE: &[u32] = &[
    0x00a1, 0x00ad, 0x00ae, 0x0378, 0x037a, 0x0380, 0x0384, 0x038b, 0x038c, 0x038d,
    0x038e, 0x03a2, 0x03a3, 0x0530, 0x0531, 0x0557, 0x0559, 0x058b, 0x058d, 0x0590,
    0x0591, 0x05c8, 0x05d0, 0x05eb, 0x05ef, 0x05f5, 0x0606, 0x061c, 0x061d, 0x06dd,
    0x06de, 0x070e, 0x0710, 0x074b, 0x074d, 0x07b2, 0x07c0, 0x07fb, 0x07fd, 0x082e,
    0x0830, 0x083f, 0x0840, 0x085c, 0x085e, 0x085f, 0x0860, 0x086b, 0x0870, 0x0890,
    0x0897, 0x08e2, 0x08e3, 0x0984, 0x0985, 0x098d, 0x098f, 0x0991, 0x0993, 0x09a9,
    0x09aa, 0x09b1, 0x09b2, 0x09b3, 0x09b6, 0x09ba, 0x09bc, 0x09c5, 0x09c7, 0x09c9,
    0x09cb, 0x09cf, 0x09d7, 0x09d8, 0x09dc, 0x09de, 0x09df, 0x09e4, 0x09e6, 0x09ff,
    0x0a01, 0x0a04, 0x0a05, 0x0a0b, 0x0a0f, 0x0a11, 0x0a13, 0x0a29, 0x0a2a, 0x0a31,
    0x0a32, 0x0a34, 0x0a35, 0x0a37, 0x0a38, 0x0a3a, 0x0a3c, 0x0a3d, 0x0a3e, 0x0a43,
    0x0a47, 0x0a49, 0x0a4b, 0x0a4e, 0x0a51, 0x0a52, 0x0a59, 0x0a5d, 0x0a5e, 0x0a5f,
    0x0a66, 0x0a77, 0x0a81, 0x0a84, 0x0a85, 0x0a8e, 0x0a8f, 0x0a92, 0x0a93, 0x0aa9,
    0x0aaa, 0x0ab1, 0x0ab2, 0x0ab4, 0x0ab5, 0x0aba, 0x0abc, 0x0ac6, 0x0ac7, 0x0aca,
    0x0acb, 0x0ace, 0x0ad0, 0x0ad1, 0x0ae0, 0x0ae4, 0x0ae6, 0x0af2, 0x0af9, 0x0b00,
    0x0b01, 0x0b04, 0x0b05, 0x0b0d, 0x0b0f, 0x0b11, 0x0b13, 0x0b29, 0x0b2a, 0x0b31,
    0x0b32, 0x0b34, 0x0b35, 0x0b3a, 0x0b3c, 0x0b45, 0x0b47, 0x0b49, 0x0b4b, 0x0b4e,
    0x0b55, 0x0b58, 0x0b5c, 0x0b5e, 0x0b5f, 0x0b64, 0x0b66, 0x0b78, 0x0b82, 0x0b84,
    0x0b85, 0x0b8b, 0x0b8e, 0x0b91, 0x0b92, 0x0b96, 0x0b99, 0x0b9b, 0x0b9c, 0x0b9d,
    0x0b9e, 0x0ba0, 0x0ba3, 0x0ba5, 0x0ba8, 0x0bab, 0x0bae, 0x0bba, 0x0bbe, 0x0bc3,
    0x0bc6, 0x0bc9, 0x0bca, 0x0bce, 0x0bd0, 0x0bd1, 0x0bd7, 0x0bd8, 0x0be6, 0x0bfb,
    0x0c00, 0x0c0d, 0x0c0e, 0x0c11, 0x0c12, 0x0c29, 0x0c2a, 0x0c3a, 0x0c3c, 0x0c45,
    0x0c46, 0x0c49, 0x0c4a, 0x0c4e, 0x0c55, 0x0c57, 0x0c58, 0x0c5b, 0x0c5c, 0x0c5e,
    0x0c60, 0x0c64, 0x0c66, 0x0c70, 0x0c77, 0x0c8d, 0x0c8e, 0x0c91, 0x0c92, 0x0ca9,
    0x0caa, 0x0cb4, 0x0cb5, 0x0cba, 0x0cbc, 0x0cc5, 0x0cc6, 0x0cc9, 0x0cca, 0x0cce,
    0x0cd5, 0x0cd7, 0x0cdc, 0x0cdf, 0x0ce0, 0x0ce4, 0x0ce6, 0x0cf0, 0x0cf1, 0x0cf4,
    0x0d00, 0x0d0d, 0x0d0e, 0x0d11, 0x0d12, 0x0d45, 0x0d46, 0x0d49, 0x0d4a, 0x0d50,
    0x0d54, 0x0d64, 0x0d66, 0x0d80, 0x0d81, 0x0d84, 0x0d85, 0x0d97, 0x0d9a, 0x0db2,
    0x0db3, 0x0dbc, 0x0dbd, 0x0dbe, 0x0dc0, 0x0dc7, 0x0dca, 0x0dcb, 0x0dcf, 0x0dd5,
    0x0dd6, 0x0dd7, 0x0dd8, 0x0de0, 0x0de6, 0x0df0, 0x0df2, 0x0df5, 0x0e01, 0x0e3b,
    0x0e3f, 0x0e5c, 0x0e81, 0x0e83, 0x0e84, 0x0e85, 0x0e86, 0x0e8b, 0x0e8c, 0x0ea4,
    0x0ea5, 0x0ea6, 0x0ea7, 0x0ebe, 0x0ec0, 0x0ec5, 0x0ec6, 0x0ec7, 0x0ec8, 0x0ecf,
    0x0ed0, 0x0eda, 0x0edc, 0x0ee0, 0x0f00, 0x0f48, 0x0f49, 0x0f6d, 0x0f71, 0x0f98,
    0x0f99, 0x0fbd, 0x0fbe, 0x0fcd, 0x0fce, 0x0fdb, 0x1000, 0x10c6, 0x10c7, 0x10c8,
    0x10cd, 0x10ce, 0x10d0, 0x1249, 0x124a, 0x124e, 0x1250, 0x1257, 0x1258, 0x1259,
    0x125a, 0x125e, 0x1260, 0x1289, 0x128a, 0x128e, 0x1290, 0x12b1, 0x12b2, 0x12b6,
    0x12b8, 0x12bf, 0x12c0, 0x12c1, 0x12c2, 0x12c6, 0x12c8, 0x12d7, 0x12d8, 0x1311,
    0x1312, 0x1316, 0x1318, 0x135b, 0x135d, 0x137d, 0x1380, 0x139a, 0x13a0, 0x13f6,
    0x13f8, 0x13fe, 0x1400, 0x1680, 0x1681, 0x169d, 0x16a0, 0x16f9, 0x1700, 0x1716,
    0x171f, 0x1737, 0x1740, 0x1754, 0x1760, 0x176d, 0x176e, 0x1771, 0x1772, 0x1774,
    0x1780, 0x17de, 0x17e0, 0x17ea, 0x17f0, 0x17fa, 0x1800, 0x180e, 0x180f, 0x181a,
    0x1820, 0x1879, 0x1880, 0x18ab, 0x18b0, 0x18f6, 0x1900, 0x191f, 0x1920, 0x192c,
    0x1930, 0x193c, 0x1940, 0x1941, 0x1944, 0x196e, 0x1970, 0x1975, 0x1980, 0x19ac,
    0x19b0, 0x19ca, 0x19d0, 0x19db, 0x19de, 0x1a1c, 0x1a1e, 0x1a5f, 0x1a60, 0x1a7d,
    0x1a7f, 0x1a8a, 0x1a90, 0x1a9a, 0x1aa0, 0x1aae, 0x1ab0, 0x1ade, 0x1ae0, 0x1aec,
    0x1b00, 0x1b4d, 0x1b4e, 0x1bf4, 0x1bfc, 0x1c38, 0x1c3b, 0x1c4a, 0x1c4d, 0x1c8b,
    0x1c90, 0x1cbb, 0x1cbd, 0x1cc8, 0x1cd0, 0x1cfb, 0x1d00, 0x1f16, 0x1f18, 0x1f1e,
    0x1f20, 0x1f46, 0x1f48, 0x1f4e, 0x1f50, 0x1f58, 0x1f59, 0x1f5a, 0x1f5b, 0x1f5c,
    0x1f5d, 0x1f5e, 0x1f5f, 0x1f7e, 0x1f80, 0x1fb5, 0x1fb6, 0x1fc5, 0x1fc6, 0x1fd4,
    0x1fd6, 0x1fdc, 0x1fdd, 0x1ff0, 0x1ff2, 0x1ff5, 0x1ff6, 0x1fff, 0x2010, 0x2028,
    0x2030, 0x205f, 0x2070, 0x2072, 0x2074, 0x208f, 0x2090, 0x209d, 0x20a0, 0x20c2,
    0x20d0, 0x20f1, 0x2100, 0x218c, 0x2190, 0x242a, 0x2440, 0x244b, 0x2460, 0x2b74,
    0x2b76, 0x2cf4, 0x2cf9, 0x2d26, 0x2d27, 0x2d28, 0x2d2d, 0x2d2e, 0x2d30, 0x2d68,
    0x2d6f, 0x2d71, 0x2d7f, 0x2d97, 0x2da0, 0x2da7, 0x2da8, 0x2daf, 0x2db0, 0x2db7,
    0x2db8, 0x2dbf, 0x2dc0, 0x2dc7, 0x2dc8, 0x2dcf, 0x2dd0, 0x2dd7, 0x2dd8, 0x2ddf,
    0x2de0, 0x2e5e, 0x2e80, 0x2e9a, 0x2e9b, 0x2ef4, 0x2f00, 0x2fd6, 0x2ff0, 0x3000,
    0x3001, 0x3040, 0x3041, 0x3097, 0x3099, 0x3100, 0x3105, 0x3130, 0x3131, 0x318f,
    0x3190, 0x31e6, 0x31ef, 0x321f, 0x3220, 0xa48d, 0xa490, 0xa4c7, 0xa4d0, 0xa62c,
    0xa640, 0xa6f8, 0xa700, 0xa7dd, 0xa7f1, 0xa82d, 0xa830, 0xa83a, 0xa840, 0xa878,
    0xa880, 0xa8c6, 0xa8ce, 0xa8da, 0xa8e0, 0xa954, 0xa95f, 0xa97d, 0xa980, 0xa9ce,
    0xa9cf, 0xa9da, 0xa9de, 0xa9ff, 0xaa00, 0xaa37, 0xaa40, 0xaa4e, 0xaa50, 0xaa5a,
    0xaa5c, 0xaac3, 0xaadb, 0xaaf7, 0xab01, 0xab07, 0xab09, 0xab0f, 0xab11, 0xab17,
    0xab20, 0xab27, 0xab28, 0xab2f, 0xab30, 0xab6c, 0xab70, 0xabee, 0xabf0, 0xabfa,
    0xac00, 0xd7a4, 0xd7b0, 0xd7c7, 0xd7cb, 0xd7fc, 0xf900, 0xfa6e, 0xfa70, 0xfada,
    0xfb00, 0xfb07, 0xfb13, 0xfb18, 0xfb1d, 0xfb37, 0xfb38, 0xfb3d, 0xfb3e, 0xfb3f,
    0xfb40, 0xfb42, 0xfb43, 0xfb45, 0xfb46, 0xfdd0, 0xfdf0, 0xfe1a, 0xfe20, 0xfe53,
    0xfe54, 0xfe67, 0xfe68, 0xfe6c, 0xfe70, 0xfe75, 0xfe76, 0xfefd, 0xff01, 0xffbf,
    0xffc2, 0xffc8, 0xffca, 0xffd0, 0xffd2, 0xffd8, 0xffda, 0xffdd, 0xffe0, 0xffe7,
    0xffe8, 0xffef, 0xfffc, 0xfffe, 0x10000, 0x1000c, 0x1000d, 0x10027, 0x10028, 0x1003b,
    0x1003c, 0x1003e, 0x1003f, 0x1004e, 0x10050, 0x1005e, 0x10080, 0x100fb, 0x10100, 0x10103,
    0x10107, 0x10134, 0x10137, 0x1018f, 0x10190, 0x1019d, 0x101a0, 0x101a1, 0x101d0, 0x101fe,
    0x10280, 0x1029d, 0x102a0, 0x102d1, 0x102e0, 0x102fc, 0x10300, 0x10324, 0x1032d, 0x1034b,
    0x10350, 0x1037b, 0x10380, 0x1039e, 0x1039f, 0x103c4, 0x103c8, 0x103d6, 0x10400, 0x1049e,
    0x104a0, 0x104aa, 0x104b0, 0x104d4, 0x104d8, 0x104fc, 0x10500, 0x10528, 0x10530, 0x10564,
    0x1056f, 0x1057b, 0x1057c, 0x1058b, 0x1058c, 0x10593, 0x10594, 0x10596, 0x10597, 0x105a2,
    0x105a3, 0x105b2, 0x105b3, 0x105ba, 0x105bb, 0x105bd, 0x105c0, 0x105f4, 0x10600, 0x10737,
    0x10740, 0x10756, 0x10760, 0x10768, 0x10780, 0x10786, 0x10787, 0x107b1, 0x107b2, 0x107bb,
    0x10800, 0x10806, 0x10808, 0x10809, 0x1080a, 0x10836, 0x10837, 0x10839, 0x1083c, 0x1083d,
    0x1083f, 0x10856, 0x10857, 0x1089f, 0x108a7, 0x108b0, 0x108e0, 0x108f3, 0x108f4, 0x108f6,
    0x108fb, 0x1091c, 0x1091f, 0x1093a, 0x1093f, 0x1095a, 0x10980, 0x109b8, 0x109bc, 0x109d0,
    0x109d2, 0x10a04, 0x10a05, 0x10a07, 0x10a0c, 0x10a14, 0x10a15, 0x10a18, 0x10a19, 0x10a36,
    0x10a38, 0x10a3b, 0x10a3f, 0x10a49, 0x10a50, 0x10a59, 0x10a60, 0x10aa0, 0x10ac0, 0x10ae7,
    0x10aeb, 0x10af7, 0x10b00, 0x10b36, 0x10b39, 0x10b56, 0x10b58, 0x10b73, 0x10b78, 0x10b92,
    0x10b99, 0x10b9d, 0x10ba9, 0x10bb0, 0x10c00, 0x10c49, 0x10c80, 0x10cb3, 0x10cc0, 0x10cf3,
    0x10cfa, 0x10d28, 0x10d30, 0x10d3a, 0x10d40, 0x10d66, 0x10d69, 0x10d86, 0x10d8e, 0x10d90,
    0x10e60, 0x10e7f, 0x10e80, 0x10eaa, 0x10eab, 0x10eae, 0x10eb0, 0x10eb2, 0x10ec2, 0x10ec8,
    0x10ed0, 0x10ed9, 0x10efa, 0x10f28, 0x10f30, 0x10f5a, 0x10f70, 0x10f8a, 0x10fb0, 0x10fcc,
    0x10fe0, 0x10ff7, 0x11000, 0x1104e, 0x11052, 0x11076, 0x1107f, 0x110bd, 0x110be, 0x110c3,
    0x110d0, 0x110e9, 0x110f0, 0x110fa, 0x11100, 0x11135, 0x11136, 0x11148, 0x11150, 0x11177,
    0x11180, 0x111e0, 0x111e1, 0x111f5, 0x11200, 0x11212, 0x11213, 0x11242, 0x11280, 0x11287,
    0x11288, 0x11289, 0x1128a, 0x1128e, 0x1128f, 0x1129e, 0x1129f, 0x112aa, 0x112b0, 0x112eb,
    0x112f0, 0x112fa, 0x11300, 0x11304, 0x11305, 0x1130d, 0x1130f, 0x11311, 0x11313, 0x11329,
    0x1132a, 0x11331, 0x11332, 0x11334, 0x11335, 0x1133a, 0x1133b, 0x11345, 0x11347, 0x11349,
    0x1134b, 0x1134e, 0x11350, 0x11351, 0x11357, 0x11358, 0x1135d, 0x11364, 0x11366, 0x1136d,
    0x11370, 0x11375, 0x11380, 0x1138a, 0x1138b, 0x1138c, 0x1138e, 0x1138f, 0x11390, 0x113b6,
    0x113b7, 0x113c1, 0x113c2, 0x113c3, 0x113c5, 0x113c6, 0x113c7, 0x113cb, 0x113cc, 0x113d6,
    0x113d7, 0x113d9, 0x113e1, 0x113e3, 0x11400, 0x1145c, 0x1145d, 0x11462, 0x11480, 0x114c8,
    0x114d0, 0x114da, 0x11580, 0x115b6, 0x115b8, 0x115de, 0x11600, 0x11645, 0x11650, 0x1165a,
    0x11660, 0x1166d, 0x11680, 0x116ba, 0x116c0, 0x116ca, 0x116d0, 0x116e4, 0x11700, 0x1171b,
    0x1171d, 0x1172c, 0x11730, 0x11747, 0x11800, 0x1183c, 0x118a0, 0x118f3, 0x118ff, 0x11907,
    0x11909, 0x1190a, 0x1190c, 0x11914, 0x11915, 0x11917, 0x11918, 0x11936, 0x11937, 0x11939,
    0x1193b, 0x11947, 0x11950, 0x1195a, 0x119a0, 0x119a8, 0x119aa, 0x119d8, 0x119da, 0x119e5,
    0x11a00, 0x11a48, 0x11a50, 0x11aa3, 0x11ab0, 0x11af9, 0x11b00, 0x11b0a, 0x11b60, 0x11b68,
    0x11bc0, 0x11be2, 0x11bf0, 0x11bfa, 0x11c00, 0x11c09, 0x11c0a, 0x11c37, 0x11c38, 0x11c46,
    0x11c50, 0x11c6d, 0x11c70, 0x11c90, 0x11c92, 0x11ca8, 0x11ca9, 0x11cb7, 0x11d00, 0x11d07,
    0x11d08, 0x11d0a, 0x11d0b, 0x11d37, 0x11d3a, 0x11d3b, 0x11d3c, 0x11d3e, 0x11d3f, 0x11d48,
    0x11d50, 0x11d5a, 0x11d60, 0x11d66, 0x11d67, 0x11d69, 0x11d6a, 0x11d8f, 0x11d90, 0x11d92,
    0x11d93, 0x11d99, 0x11da0, 0x11daa, 0x11db0, 0x11ddc, 0x11de0, 0x11dea, 0x11ee0, 0x11ef9,
    0x11f00, 0x11f11, 0x11f12, 0x11f3b, 0x11f3e, 0x11f5b, 0x11fb0, 0x11fb1, 0x11fc0, 0x11ff2,
    0x11fff, 0x1239a, 0x12400, 0x1246f, 0x12470, 0x12475, 0x12480, 0x12544, 0x12f90, 0x12ff3,
    0x13000, 0x13430, 0x13440, 0x13456, 0x13460, 0x143fb, 0x14400, 0x14647, 0x16100, 0x1613a,
    0x16800, 0x16a39, 0x16a40, 0x16a5f, 0x16a60, 0x16a6a, 0x16a6e, 0x16abf, 0x16ac0, 0x16aca,
    0x16ad0, 0x16aee, 0x16af0, 0x16af6, 0x16b00, 0x16b46, 0x16b50, 0x16b5a, 0x16b5b, 0x16b62,
    0x16b63, 0x16b78, 0x16b7d, 0x16b90, 0x16d40, 0x16d7a, 0x16e40, 0x16e9b, 0x16ea0, 0x16eb9,
    0x16ebb, 0x16ed4, 0x16f00, 0x16f4b, 0x16f4f, 0x16f88, 0x16f8f, 0x16fa0, 0x16fe0, 0x16fe5,
    0x16ff0, 0x16ff7, 0x17000, 0x18cd6, 0x18cff, 0x18d1f, 0x18d80, 0x18df3, 0x1aff0, 0x1aff4,
    0x1aff5, 0x1affc, 0x1affd, 0x1afff, 0x1b000, 0x1b123, 0x1b132, 0x1b133, 0x1b150, 0x1b153,
    0x1b155, 0x1b156, 0x1b164, 0x1b168, 0x1b170, 0x1b2fc, 0x1bc00, 0x1bc6b, 0x1bc70, 0x1bc7d,
    0x1bc80, 0x1bc89, 0x1bc90, 0x1bc9a, 0x1bc9c, 0x1bca0, 0x1cc00, 0x1ccfd, 0x1cd00, 0x1ceb4,
    0x1ceba, 0x1ced1, 0x1cee0, 0x1cef1, 0x1cf00, 0x1cf2e, 0x1cf30, 0x1cf47, 0x1cf50, 0x1cfc4,
    0x1d000, 0x1d0f6, 0x1d100, 0x1d127, 0x1d129, 0x1d173, 0x1d17b, 0x1d1eb, 0x1d200, 0x1d246,
    0x1d2c0, 0x1d2d4, 0x1d2e0, 0x1d2f4, 0x1d300, 0x1d357, 0x1d360, 0x1d379, 0x1d400, 0x1d455,
    0x1d456, 0x1d49d, 0x1d49e, 0x1d4a0, 0x1d4a2, 0x1d4a3, 0x1d4a5, 0x1d4a7, 0x1d4a9, 0x1d4ad,
    0x1d4ae, 0x1d4ba, 0x1d4bb, 0x1d4bc, 0x1d4bd, 0x1d4c4, 0x1d4c5, 0x1d506, 0x1d507, 0x1d50b,
    0x1d50d, 0x1d515, 0x1d516, 0x1d51d, 0x1d51e, 0x1d53a, 0x1d53b, 0x1d53f, 0x1d540, 0x1d545,
    0x1d546, 0x1d547, 0x1d54a, 0x1d551, 0x1d552, 0x1d6a6, 0x1d6a8, 0x1d7cc, 0x1d7ce, 0x1da8c,
    0x1da9b, 0x1daa0, 0x1daa1, 0x1dab0, 0x1df00, 0x1df1f, 0x1df25, 0x1df2b, 0x1e000, 0x1e007,
    0x1e008, 0x1e019, 0x1e01b, 0x1e022, 0x1e023, 0x1e025, 0x1e026, 0x1e02b, 0x1e030, 0x1e06e,
    0x1e08f, 0x1e090, 0x1e100, 0x1e12d, 0x1e130, 0x1e13e, 0x1e140, 0x1e14a, 0x1e14e, 0x1e150,
    0x1e290, 0x1e2af, 0x1e2c0, 0x1e2fa, 0x1e2ff, 0x1e300, 0x1e4d0, 0x1e4fa, 0x1e5d0, 0x1e5fb,
    0x1e5ff, 0x1e600, 0x1e6c0, 0x1e6df, 0x1e6e0, 0x1e6f6, 0x1e6fe, 0x1e700, 0x1e7e0, 0x1e7e7,
    0x1e7e8, 0x1e7ec, 0x1e7ed, 0x1e7ef, 0x1e7f0, 0x1e7ff, 0x1e800, 0x1e8c5, 0x1e8c7, 0x1e8d7,
    0x1e900, 0x1e94c, 0x1e950, 0x1e95a, 0x1e95e, 0x1e960, 0x1ec71, 0x1ecb5, 0x1ed01, 0x1ed3e,
    0x1ee00, 0x1ee04, 0x1ee05, 0x1ee20, 0x1ee21, 0x1ee23, 0x1ee24, 0x1ee25, 0x1ee27, 0x1ee28,
    0x1ee29, 0x1ee33, 0x1ee34, 0x1ee38, 0x1ee39, 0x1ee3a, 0x1ee3b, 0x1ee3c, 0x1ee42, 0x1ee43,
    0x1ee47, 0x1ee48, 0x1ee49, 0x1ee4a, 0x1ee4b, 0x1ee4c, 0x1ee4d, 0x1ee50, 0x1ee51, 0x1ee53,
    0x1ee54, 0x1ee55, 0x1ee57, 0x1ee58, 0x1ee59, 0x1ee5a, 0x1ee5b, 0x1ee5c, 0x1ee5d, 0x1ee5e,
    0x1ee5f, 0x1ee60, 0x1ee61, 0x1ee63, 0x1ee64, 0x1ee65, 0x1ee67, 0x1ee6b, 0x1ee6c, 0x1ee73,
    0x1ee74, 0x1ee78, 0x1ee79, 0x1ee7d, 0x1ee7e, 0x1ee7f, 0x1ee80, 0x1ee8a, 0x1ee8b, 0x1ee9c,
    0x1eea1, 0x1eea4, 0x1eea5, 0x1eeaa, 0x1eeab, 0x1eebc, 0x1eef0, 0x1eef2, 0x1f000, 0x1f02c,
    0x1f030, 0x1f094, 0x1f0a0, 0x1f0af, 0x1f0b1, 0x1f0c0, 0x1f0c1, 0x1f0d0, 0x1f0d1, 0x1f0f6,
    0x1f100, 0x1f1ae, 0x1f1e6, 0x1f203, 0x1f210, 0x1f23c, 0x1f240, 0x1f249, 0x1f250, 0x1f252,
    0x1f260, 0x1f266, 0x1f300, 0x1f6d9, 0x1f6dc, 0x1f6ed, 0x1f6f0, 0x1f6fd, 0x1f700, 0x1f7da,
    0x1f7e0, 0x1f7ec, 0x1f7f0, 0x1f7f1, 0x1f800, 0x1f80c, 0x1f810, 0x1f848, 0x1f850, 0x1f85a,
    0x1f860, 0x1f888, 0x1f890, 0x1f8ae, 0x1f8b0, 0x1f8bc, 0x1f8c0, 0x1f8c2, 0x1f8d0, 0x1f8d9,
    0x1f900, 0x1fa58, 0x1fa60, 0x1fa6e, 0x1fa70, 0x1fa7d, 0x1fa80, 0x1fa8b, 0x1fa8e, 0x1fac7,
    0x1fac8, 0x1fac9, 0x1facd, 0x1fadd, 0x1fadf, 0x1faeb, 0x1faef, 0x1faf9, 0x1fb00, 0x1fb93,
    0x1fb94, 0x1fbfb, 0x20000, 0x2a6e0, 0x2a700, 0x2b81e, 0x2b820, 0x2ceae, 0x2ceb0, 0x2ebe1,
    0x2ebf0, 0x2ee5e, 0x2f800, 0x2fa1e, 0x30000, 0x3134b, 0x31350, 0x3347a, 0xe0100, 0xe01f0,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_errors_match_go() {
        for (path, version, expected) in [
            (
                "x.y/z@v1",
                "v2.0.0",
                "x.y/z@v1@v2.0.0: invalid version: should be v1, not v2",
            ),
            (
                "x.y/z@v1",
                "none",
                "x.y/z@v1@none: invalid version: not a semantic version",
            ),
            (
                "x.y/z@v1.0",
                "v1.0.0",
                r#"malformed module path "x.y/z@v1.0": path can contain major version only"#,
            ),
            (
                "x.y/z",
                "v0.0.0",
                "x.y/z@v0.0.0: invalid version: should be , not v0",
            ),
        ] {
            assert_eq!(check(path, version).unwrap_err().to_string(), expected);
        }
        assert_eq!(
            check_path_major("v2.0.0", "v1").unwrap_err().to_string(),
            r#"version "v2.0.0" invalid: should be v1, not v2"#
        );
        assert_eq!(
            check_file_path("x.y/z\u{200d}").unwrap_err().to_string(),
            r#"malformed file path "x.y/z\u200d": invalid char '\u200d'"#
        );
    }

    #[test]
    fn version_ordering() {
        let make_version = |version: &str| Version {
            path: "x.y/z@v1".to_owned(),
            version: version.to_owned(),
        };
        let mut versions =
            ["v1.1.0", "v1.0.0/z", "v1.0.0/a", "v1.0.0", "v1.0.0-rc"].map(make_version);
        versions.sort_unstable_by(Version::compare);
        assert_eq!(
            versions.each_ref().map(Version::version),
            ["v1.0.0-rc", "v1.0.0", "v1.0.0/a", "v1.0.0/z", "v1.1.0"],
        );
    }

    // checkTests from CUE v0.18.0 mod/module/module_test.go.
    #[test]
    fn check_module_versions() {
        let cases = [
            ("rsc.io/quote@v0", "0.1.0", false),
            ("rsc io/quote", "v1.0.0", false),
            ("github.com/go-yaml/yaml@v0", "v0.8.0", true),
            ("github.com/go-yaml/yaml@v1", "v1.0.0", true),
            ("github.com/go-yaml/yaml", "v2.0.0", false),
            ("github.com/go-yaml/yaml@v1", "v2.1.5", false),
            ("github.com/go-yaml/yaml@v3.0", "v3.0.0", false),
            ("github.com/go-yaml/yaml@v2", "v1.0.0", false),
            ("github.com/go-yaml/yaml@v2", "v2.0.0", true),
            ("github.com/go-yaml/yaml@v2", "v2.1.5", true),
            ("github.com/go-yaml/yaml@v2", "v3.0.0", false),
            ("rsc.io/quote", "v17.0.0", false),
        ];
        for (path, version, ok) in cases {
            let result = check(path, version);
            assert_eq!(result.is_ok(), ok, "{path} at {version}: {result:?}");
        }

        // OCI tags have a 128-character limit, including the leading v.
        for (zeroes, ok) in [(126, true), (127, false)] {
            let major = format!("v1{}", "0".repeat(zeroes));
            let path = format!("github.com/go-yaml/yaml@{major}");
            let version = format!("{major}.0.0");
            assert_eq!(check(&path, &version).is_ok(), ok, "{path}");
        }
    }

    // checkPathTests from CUE v0.18.0 mod/module/module_test.go.
    const PATH_CASES: &[(&str, &str, &str, &str)] = &[
        ("x.y/z", "", "", ""),
        ("x.y", "", "", ""),
        (
            "",
            "empty string",
            "malformed import path \"\": empty string",
            "malformed file path \"\": empty string",
        ),
        (
            "/x.y/z",
            "empty path element",
            "malformed import path \"/x.y/z\": empty path element",
            "malformed file path \"/x.y/z\": empty path element",
        ),
        (
            "x./z",
            "trailing '.' in path element",
            "malformed import path \"x./z\": trailing dot in path element",
            "malformed file path \"x./z\": trailing dot in path element",
        ),
        (".x/z", "leading '.' in path element", "", ""),
        (
            "-x/z",
            "leading dash",
            "malformed import path \"-x/z\": leading dash",
            "",
        ),
        (
            "x..y/z",
            "path does not conform to OCI repository name restrictions; see https://github.com/opencontainers/distribution-spec/blob/HEAD/spec.md#pulling-manifests",
            "",
            "",
        ),
        (
            "x.y/z/../../w",
            "invalid path element \"..\"",
            "malformed import path \"x.y/z/../../w\": invalid path element \"..\"",
            "malformed file path \"x.y/z/../../w\": invalid path element \"..\"",
        ),
        (
            "x.y//z",
            "double slash",
            "malformed import path \"x.y//z\": double slash",
            "malformed file path \"x.y//z\": double slash",
        ),
        (
            "x.y/z//w",
            "double slash",
            "malformed import path \"x.y/z//w\": double slash",
            "malformed file path \"x.y/z//w\": double slash",
        ),
        (
            "x.y/z/",
            "trailing slash",
            "malformed import path \"x.y/z/\": trailing slash",
            "malformed file path \"x.y/z/\": trailing slash",
        ),
        ("x.y/z/v0", "", "", ""),
        ("x.y/z/v1", "", "", ""),
        ("x.y/z/v2", "", "", ""),
        ("x.y/z/v2.0", "", "", ""),
        ("X.y/z", "invalid char 'X'", "", ""),
        (
            "!x.y/z",
            "invalid char '!'",
            "malformed import path \"!x.y/z\": invalid char '!'",
            "",
        ),
        ("_x.y/z", "leading '_' in path element", "", ""),
        (
            "x.y!/z",
            "invalid char '!'",
            "malformed import path \"x.y!/z\": invalid char '!'",
            "",
        ),
        (
            "x.y\"/z",
            "invalid char '\"'",
            r#"malformed import path "x.y\"/z": invalid char '"'"#,
            r#"malformed file path "x.y\"/z": invalid char '"'"#,
        ),
        (
            "x.y#/z",
            "invalid char '#'",
            "malformed import path \"x.y#/z\": invalid char '#'",
            "",
        ),
        (
            "x.y$/z",
            "invalid char '$'",
            "malformed import path \"x.y$/z\": invalid char '$'",
            "",
        ),
        (
            "x.y%/z",
            "invalid char '%'",
            "malformed import path \"x.y%/z\": invalid char '%'",
            "",
        ),
        (
            "x.y&/z",
            "invalid char '&'",
            "malformed import path \"x.y&/z\": invalid char '&'",
            "",
        ),
        (
            "x.y'/z",
            r#"invalid char '\''"#,
            r#"malformed import path "x.y'/z": invalid char '\''"#,
            r#"malformed file path "x.y'/z": invalid char '\''"#,
        ),
        (
            "x.y(/z",
            "invalid char '('",
            "malformed import path \"x.y(/z\": invalid char '('",
            "",
        ),
        (
            "x.y)/z",
            "invalid char ')'",
            "malformed import path \"x.y)/z\": invalid char ')'",
            "",
        ),
        (
            "x.y*/z",
            "invalid char '*'",
            "malformed import path \"x.y*/z\": invalid char '*'",
            "malformed file path \"x.y*/z\": invalid char '*'",
        ),
        ("x.y+/z", "invalid char '+'", "", ""),
        (
            "x.y,/z",
            "invalid char ','",
            "malformed import path \"x.y,/z\": invalid char ','",
            "",
        ),
        ("x.y-/z", "trailing '-' in path element", "", ""),
        (
            "x.y./zt",
            "trailing '.' in path element",
            "malformed import path \"x.y./zt\": trailing dot in path element",
            "malformed file path \"x.y./zt\": trailing dot in path element",
        ),
        (
            "x.y:/z",
            "invalid char ':'",
            "malformed import path \"x.y:/z\": invalid char ':'",
            "malformed file path \"x.y:/z\": invalid char ':'",
        ),
        (
            "x.y;/z",
            "invalid char ';'",
            "malformed import path \"x.y;/z\": invalid char ';'",
            "malformed file path \"x.y;/z\": invalid char ';'",
        ),
        (
            "x.y</z",
            "invalid char '<'",
            "malformed import path \"x.y</z\": invalid char '<'",
            "malformed file path \"x.y</z\": invalid char '<'",
        ),
        (
            "x.y=/z",
            "invalid char '='",
            "malformed import path \"x.y=/z\": invalid char '='",
            "",
        ),
        (
            "x.y>/z",
            "invalid char '>'",
            "malformed import path \"x.y>/z\": invalid char '>'",
            "malformed file path \"x.y>/z\": invalid char '>'",
        ),
        (
            "x.y?/z",
            "invalid char '?'",
            "malformed import path \"x.y?/z\": invalid char '?'",
            "malformed file path \"x.y?/z\": invalid char '?'",
        ),
        (
            "x.y@/z",
            "module path inappropriately contains version",
            "malformed import path \"x.y@/z\": import paths can only contain a major version specifier",
            "",
        ),
        (
            "x.y[/z",
            "invalid char '['",
            "malformed import path \"x.y[/z\": invalid char '['",
            "",
        ),
        (
            "x.y\\/z",
            r#"invalid char '\\'"#,
            r#"malformed import path "x.y\\/z": invalid char '\\'"#,
            r#"malformed file path "x.y\\/z": invalid char '\\'"#,
        ),
        (
            "x.y]/z",
            "invalid char ']'",
            "malformed import path \"x.y]/z\": invalid char ']'",
            "",
        ),
        (
            "x.y^/z",
            "invalid char '^'",
            "malformed import path \"x.y^/z\": invalid char '^'",
            "",
        ),
        ("x.y_/z", "trailing '_' in path element", "", ""),
        (
            "x.y`/z",
            "invalid char '`'",
            "malformed import path \"x.y`/z\": invalid char '`'",
            "malformed file path \"x.y`/z\": invalid char '`'",
        ),
        (
            "x.y{/z",
            "invalid char '{'",
            "malformed import path \"x.y{/z\": invalid char '{'",
            "",
        ),
        (
            "x.y}/z",
            "invalid char '}'",
            "malformed import path \"x.y}/z\": invalid char '}'",
            "",
        ),
        ("x.y~/z", "invalid char '~'", "", ""),
        (
            "x.y/z!",
            "invalid char '!'",
            "malformed import path \"x.y/z!\": invalid char '!'",
            "",
        ),
        (
            "x.y/z\"",
            "invalid char '\"'",
            r#"malformed import path "x.y/z\"": invalid char '"'"#,
            r#"malformed file path "x.y/z\"": invalid char '"'"#,
        ),
        (
            "x.y/z#",
            "invalid char '#'",
            "malformed import path \"x.y/z#\": invalid char '#'",
            "",
        ),
        (
            "x.y/z$",
            "invalid char '$'",
            "malformed import path \"x.y/z$\": invalid char '$'",
            "",
        ),
        (
            "x.y/z%",
            "invalid char '%'",
            "malformed import path \"x.y/z%\": invalid char '%'",
            "",
        ),
        (
            "x.y/z&",
            "invalid char '&'",
            "malformed import path \"x.y/z&\": invalid char '&'",
            "",
        ),
        (
            "x.y/z'",
            r#"invalid char '\''"#,
            r#"malformed import path "x.y/z'": invalid char '\''"#,
            r#"malformed file path "x.y/z'": invalid char '\''"#,
        ),
        (
            "x.y/z(",
            "invalid char '('",
            "malformed import path \"x.y/z(\": invalid char '('",
            "",
        ),
        (
            "x.y/z)",
            "invalid char ')'",
            "malformed import path \"x.y/z)\": invalid char ')'",
            "",
        ),
        (
            "x.y/z*",
            "invalid char '*'",
            "malformed import path \"x.y/z*\": invalid char '*'",
            "malformed file path \"x.y/z*\": invalid char '*'",
        ),
        ("x.y/z++", "invalid char '+'", "", ""),
        (
            "x.y/z,",
            "invalid char ','",
            "malformed import path \"x.y/z,\": invalid char ','",
            "",
        ),
        ("x.y/z-", "trailing '-' in path element", "", ""),
        ("x.y/z.t", "", "", ""),
        ("x.y/z/t", "", "", ""),
        (
            "x.y/z:",
            "invalid char ':'",
            "",
            "malformed file path \"x.y/z:\": invalid char ':'",
        ),
        (
            "x.y/z;",
            "invalid char ';'",
            "malformed import path \"x.y/z;\": invalid char ';'",
            "malformed file path \"x.y/z;\": invalid char ';'",
        ),
        (
            "x.y/z<",
            "invalid char '<'",
            "malformed import path \"x.y/z<\": invalid char '<'",
            "malformed file path \"x.y/z<\": invalid char '<'",
        ),
        (
            "x.y/z=",
            "invalid char '='",
            "malformed import path \"x.y/z=\": invalid char '='",
            "",
        ),
        (
            "x.y/z>",
            "invalid char '>'",
            "malformed import path \"x.y/z>\": invalid char '>'",
            "malformed file path \"x.y/z>\": invalid char '>'",
        ),
        (
            "x.y/z?",
            "invalid char '?'",
            "malformed import path \"x.y/z?\": invalid char '?'",
            "malformed file path \"x.y/z?\": invalid char '?'",
        ),
        (
            "x.y/z@",
            "invalid char '@'",
            "malformed import path \"x.y/z@\": invalid char '@'",
            "",
        ),
        (
            "x.y/z[",
            "invalid char '['",
            "malformed import path \"x.y/z[\": invalid char '['",
            "",
        ),
        (
            "x.y/z\\",
            r#"invalid char '\\'"#,
            r#"malformed import path "x.y/z\\": invalid char '\\'"#,
            r#"malformed file path "x.y/z\\": invalid char '\\'"#,
        ),
        (
            "x.y/z]",
            "invalid char ']'",
            "malformed import path \"x.y/z]\": invalid char ']'",
            "",
        ),
        (
            "x.y/z^",
            "invalid char '^'",
            "malformed import path \"x.y/z^\": invalid char '^'",
            "",
        ),
        ("x.y/z_", "trailing '_' in path element", "", ""),
        (
            "x.y/z`",
            "invalid char '`'",
            "malformed import path \"x.y/z`\": invalid char '`'",
            "malformed file path \"x.y/z`\": invalid char '`'",
        ),
        (
            "x.y/z{",
            "invalid char '{'",
            "malformed import path \"x.y/z{\": invalid char '{'",
            "",
        ),
        (
            "x.y/z}",
            "invalid char '}'",
            "malformed import path \"x.y/z}\": invalid char '}'",
            "",
        ),
        ("x.y/z~", "invalid char '~'", "", ""),
        ("x.y/x.foo", "", "", ""),
        (
            "x.y/aux.foo",
            "\"aux\" disallowed as path element component on Windows",
            "malformed import path \"x.y/aux.foo\": \"aux\" disallowed as path element component on Windows",
            "malformed file path \"x.y/aux.foo\": \"aux\" disallowed as path element component on Windows",
        ),
        (
            "x.y/prn",
            "\"prn\" disallowed as path element component on Windows",
            "malformed import path \"x.y/prn\": \"prn\" disallowed as path element component on Windows",
            "malformed file path \"x.y/prn\": \"prn\" disallowed as path element component on Windows",
        ),
        ("x.y/prn2", "", "", ""),
        ("x.y/com", "", "", ""),
        (
            "x.y/com1",
            "\"com1\" disallowed as path element component on Windows",
            "malformed import path \"x.y/com1\": \"com1\" disallowed as path element component on Windows",
            "malformed file path \"x.y/com1\": \"com1\" disallowed as path element component on Windows",
        ),
        (
            "x.y/com1.txt",
            "\"com1\" disallowed as path element component on Windows",
            "malformed import path \"x.y/com1.txt\": \"com1\" disallowed as path element component on Windows",
            "malformed file path \"x.y/com1.txt\": \"com1\" disallowed as path element component on Windows",
        ),
        ("x.y/calm1", "", "", ""),
        ("x.y/z~", "invalid char '~'", "", ""),
        (
            "x.y/z~0",
            "invalid char '~'",
            "malformed import path \"x.y/z~0\": trailing tilde and digits in path element",
            "",
        ),
        (
            "x.y/z~09",
            "invalid char '~'",
            "malformed import path \"x.y/z~09\": trailing tilde and digits in path element",
            "",
        ),
        ("x.y/z09", "", "", ""),
        ("x.y/z09~", "invalid char '~'", "", ""),
        ("x.y/z09~09z", "invalid char '~'", "", ""),
        (
            "x.y/z09~09z~09",
            "invalid char '~'",
            "malformed import path \"x.y/z09~09z~09\": trailing tilde and digits in path element",
            "",
        ),
        (
            "github.com/!123/logrus",
            "invalid char '!'",
            "malformed import path \"github.com/!123/logrus\": invalid char '!'",
            "",
        ),
        (
            "github.com/user/unicode/испытание",
            "invalid char 'и'",
            "malformed import path \"github.com/user/unicode/испытание\": invalid char 'и'",
            "",
        ),
        (
            "../x",
            "invalid path element \"..\"",
            "malformed import path \"../x\": invalid path element \"..\"",
            "malformed file path \"../x\": invalid path element \"..\"",
        ),
        (
            "./y",
            "invalid path element \".\"",
            "malformed import path \"./y\": invalid path element \".\"",
            "malformed file path \"./y\": invalid path element \".\"",
        ),
        (
            "x:y",
            "invalid char ':'",
            "",
            "malformed file path \"x:y\": invalid char ':'",
        ),
        (
            "\\temp\\foo",
            r#"invalid char '\\'"#,
            r#"malformed import path "\\temp\\foo": invalid char '\\'"#,
            r#"malformed file path "\\temp\\foo": invalid char '\\'"#,
        ),
        (".gitignore", "leading '.' in path element", "", ""),
        (
            ".github/ISSUE_TEMPLATE",
            "leading '.' in path element",
            "",
            "",
        ),
        (
            "x☺y",
            "invalid char '☺'",
            "malformed import path \"x☺y\": invalid char '☺'",
            "malformed file path \"x☺y\": invalid char '☺'",
        ),
        (
            "bar.com/foo.",
            "trailing '.' in path element",
            "malformed import path \"bar.com/foo.\": trailing dot in path element",
            "malformed file path \"bar.com/foo.\": trailing dot in path element",
        ),
        ("bar.com/_foo", "leading '_' in path element", "", ""),
        (
            "bar.com/foo___x",
            "path does not conform to OCI repository name restrictions; see https://github.com/opencontainers/distribution-spec/blob/HEAD/spec.md#pulling-manifests",
            "",
            "",
        ),
        ("bar.com/Sushi", "invalid char 'S'", "", ""),
        (
            "rsc io/quote",
            "invalid char ' '",
            "malformed import path \"rsc io/quote\": invalid char ' '",
            "",
        ),
        (
            "foo.com@v0",
            "module path inappropriately contains version",
            "",
            "",
        ),
        ("foo.com/bar/baz", "", "", ""),
        (
            "foo.com/bar:baz@v0",
            "module path inappropriately contains version",
            "malformed import path \"foo.com/bar:baz@v0\": package qualifier must not contain a version; use path@version:qualifier syntax",
            "malformed file path \"foo.com/bar:baz@v0\": invalid char ':'",
        ),
        (
            "foo.com/bar@v0:baz@v1",
            "module path inappropriately contains version",
            "malformed import path \"foo.com/bar@v0:baz@v1\": package qualifier must not contain a version; use path@version:qualifier syntax",
            "malformed file path \"foo.com/bar@v0:baz@v1\": invalid char ':'",
        ),
    ];

    #[test]
    fn check_paths() {
        for &(path, module_err, import_err, file_err) in PATH_CASES {
            let results = [
                (
                    check_path_without_version(path)
                        .err()
                        .map(|err| err.to_string()),
                    module_err,
                ),
                (
                    check_import_path(path).err().map(|err| err.to_string()),
                    import_err,
                ),
                (
                    check_file_path(path).err().map(|err| err.to_string()),
                    file_err,
                ),
            ];
            for (actual, expected) in results {
                assert_eq!(
                    actual.as_deref(),
                    (!expected.is_empty()).then_some(expected),
                    "{path:?}"
                );
            }
        }
    }

    // newVersionTests from CUE v0.18.0 mod/module/module_test.go.
    #[test]
    fn new_module_versions() {
        let cases = [
            (
                "github.com/foo/bar@v0",
                "v0.1.2",
                "",
                "github.com/foo/bar@v0",
                "github.com/foo/bar",
            ),
            (
                "github.com/foo/bar",
                "v3.1.2",
                "",
                "github.com/foo/bar@v3",
                "github.com/foo/bar",
            ),
            (
                "github.com/foo/bar@v1",
                "",
                "",
                "github.com/foo/bar@v1",
                "github.com/foo/bar",
            ),
            (
                "github.com/foo/bar@v1",
                "v3.1.2",
                "mismatched major version suffix in \"github.com/foo/bar@v1\" (version v3.1.2)",
                "",
                "",
            ),
            (
                "github.com/foo/bar@v1",
                "v3.1",
                "version \"v3.1\" (of module \"github.com/foo/bar@v1\") is not canonical",
                "",
                "",
            ),
            (
                "github.com/foo/bar@v1",
                "v3.10.4+build",
                "version \"v3.10.4+build\" (of module \"github.com/foo/bar@v1\") is not canonical",
                "",
                "",
            ),
            (
                "something/bad@v1",
                "v1.2.3",
                "malformed module path \"something/bad@v1\": missing dot in first path element",
                "",
                "",
            ),
            (
                "foo.com/bar",
                "",
                "path \"foo.com/bar\" has no major version",
                "",
                "",
            ),
            (
                "x.com",
                "bad",
                "version \"bad\" (of module \"x.com\") is not well formed",
                "",
                "",
            ),
            ("local", "", "", "local", "local"),
            (
                "local",
                "v0.1.2",
                "module 'local' cannot have version",
                "",
                "",
            ),
            ("local@v1", "", "module 'local' cannot have version", "", ""),
        ];
        for (path, version, expected_err, expected_path, expected_base) in cases {
            let result = new_version(path, version);
            if expected_err.is_empty() {
                let parsed = result.unwrap();
                assert_eq!(parsed.path(), expected_path);
                assert_eq!(parsed.base_path(), expected_base);
                assert_eq!(parsed.version(), version);
            } else {
                assert_eq!(result.unwrap_err().to_string(), expected_err);
            }
        }
    }

    // parseVersionTests from CUE v0.18.0 mod/module/module_test.go.
    #[test]
    fn parse_module_versions() {
        let cases = [
            ("github.com/foo/bar@v0.1.2", ""),
            (
                "github.com/foo/bar",
                r#"invalid module path@version "github.com/foo/bar""#,
            ),
            (
                "github.com/foo/bar@v0",
                r#"module version in "github.com/foo/bar@v0" is not canonical"#,
            ),
        ];
        for (input, expected_err) in cases {
            let result = parse_version(input);
            if expected_err.is_empty() {
                assert_eq!(result.unwrap().to_string(), input);
            } else {
                assert_eq!(result.unwrap_err().to_string(), expected_err);
            }
        }
    }

    #[test]
    fn parse_explicit_import_path() {
        assert_eq!(
            parse_import_path("foo.com/bar@v0:baz"),
            ImportPath {
                path: "foo.com/bar",
                version: "v0",
                qualifier: "baz",
                explicit_qualifier: true,
            }
        );
    }

    // parseImportPathTests from CUE v0.18.0 cue/ast/importpath_test.go.
    #[test]
    fn import_path_round_trips() {
        let cases = [
            (
                "stdlib/path",
                "stdlib/path",
                "",
                "path",
                false,
                "stdlib/path",
                "stdlib/path",
            ),
            ("math", "math", "", "math", false, "math", "math"),
            (
                "stdlib/path:other",
                "stdlib/path",
                "",
                "other",
                true,
                "stdlib/path:other",
                "stdlib/path:other",
            ),
            (
                "stdlib/path:",
                "stdlib/path",
                "",
                "",
                true,
                "stdlib/path:",
                "stdlib/path:",
            ),
            (
                "math:other",
                "math",
                "",
                "other",
                true,
                "math:other",
                "math:other",
            ),
            (
                "foo.com/bar@v0",
                "foo.com/bar",
                "v0",
                "bar",
                false,
                "foo.com/bar@v0",
                "foo.com/bar@v0",
            ),
            (
                "foo.com/bar@v0.2.3:xxx",
                "foo.com/bar",
                "v0.2.3",
                "xxx",
                true,
                "foo.com/bar@v0.2.3:xxx",
                "foo.com/bar@v0.2.3:xxx",
            ),
            (
                "foo.com/bar@v0.2.3-foo",
                "foo.com/bar",
                "v0.2.3-foo",
                "bar",
                false,
                "foo.com/bar@v0.2.3-foo",
                "foo.com/bar@v0.2.3-foo",
            ),
            (
                "foo.com/bar@latest",
                "foo.com/bar",
                "latest",
                "bar",
                false,
                "foo.com/bar@latest",
                "foo.com/bar@latest",
            ),
            (
                "foo.com/bar@v1.latest",
                "foo.com/bar",
                "v1.latest",
                "bar",
                false,
                "foo.com/bar@v1.latest",
                "foo.com/bar@v1.latest",
            ),
            (
                "main.test@v0",
                "main.test",
                "v0",
                "",
                false,
                "main.test@v0",
                "main.test@v0",
            ),
            (
                "foo.com/bar@v0:other",
                "foo.com/bar",
                "v0",
                "other",
                true,
                "foo.com/bar@v0:other",
                "foo.com/bar@v0:other",
            ),
            (
                "foo.com/bar@v0:bar",
                "foo.com/bar",
                "v0",
                "bar",
                true,
                "foo.com/bar@v0:bar",
                "foo.com/bar@v0",
            ),
            (
                "foo.com/bar/.../blah",
                "foo.com/bar/.../blah",
                "",
                "blah",
                false,
                "foo.com/bar/.../blah",
                "foo.com/bar/.../blah",
            ),
            (
                "foo.com/bar/...",
                "foo.com/bar/...",
                "",
                "",
                false,
                "foo.com/bar/...",
                "foo.com/bar/...",
            ),
            (
                "foo.com/bar/_foo",
                "foo.com/bar/_foo",
                "",
                "_foo",
                false,
                "foo.com/bar/_foo",
                "foo.com/bar/_foo",
            ),
            (
                "foo.com/bar/#foo",
                "foo.com/bar/#foo",
                "",
                "",
                false,
                "foo.com/bar/#foo",
                "foo.com/bar/#foo",
            ),
            (
                "strings:strings",
                "strings",
                "",
                "strings",
                true,
                "strings:strings",
                "strings",
            ),
            (".:foo", ".", "", "foo", true, ".:foo", ".:foo"),
            (":foo", ".", "", "foo", true, ".:foo", ".:foo"),
            ("", "", "", "", false, "", ""),
            (":", ".", "", "", true, ".:", "."),
        ];
        for (input, path, version, qualifier, explicit_qualifier, expected, canonical) in cases {
            let parsed = parse_import_path(input);
            assert_eq!(
                parsed,
                ImportPath {
                    path,
                    version,
                    qualifier,
                    explicit_qualifier
                },
                "{input:?}"
            );
            assert_eq!(parsed.to_string(), expected);
            assert_eq!(parsed.canonical().to_string(), canonical);
            assert_eq!(parse_import_path(canonical).to_string(), canonical);
        }
    }

    #[test]
    fn split_versions_and_unqualify_import() {
        for (input, expected) in [
            ("foo.com/bar@v0.1", ("foo.com/bar", "v0.1", true)),
            ("foo.com/bar@badvers", ("foo.com/bar", "badvers", true)),
            ("foo.com/bar", ("foo.com/bar", "", false)),
            ("foo.com/bar@", ("foo.com/bar", "", false)),
            ("foo.com/bar@v0@v1", ("foo.com/bar", "v0@v1", true)),
        ] {
            assert_eq!(split_package_version(input), expected);
        }
        assert_eq!(
            parse_import_path("foo.com/bar@v0:baz")
                .unqualified()
                .to_string(),
            "foo.com/bar@v0"
        );
    }
}
