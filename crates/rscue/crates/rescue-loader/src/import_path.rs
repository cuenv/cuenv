//! Canonical CUE import path parsing, SemVer utilities, and lexical path helpers.

use std::cmp::Ordering;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::error::LoaderError;

/// Parsed CUE import path of the form `<path>[@<major>][:<qualifier>]`.
///
/// Examples:
/// - `"strings"` -> `path = "strings"`, `major_version = None`, `qualifier = None`
/// - `"github.com/cuenv/cuenv/schema"` -> `path = "github.com/cuenv/cuenv/schema"`
/// - `"github.com/cuenv/cuenv/schema@v0:schema"` -> `major_version = Some("v0")`, `qualifier = Some("schema")`
/// - `"registry.terraform.io/cloudflare/cloudflare:cloudflare_provider"` -> `qualifier = Some("cloudflare_provider")`
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImportPath {
    /// Base import path without `@major` or `:qualifier`.
    pub path: String,
    /// Optional major version suffix (e.g. `"v0"`, `"v1"`).
    pub major_version: Option<String>,
    /// Optional explicit `:pkg` qualifier.
    pub qualifier: Option<String>,
    /// Whether the `:pkg` qualifier was explicitly written in the source string.
    pub explicit_qualifier: bool,
}

impl ImportPath {
    /// Parses a CUE import path or module-qualified package target.
    pub fn parse(raw: &str) -> Result<Self, LoaderError> {
        if raw.is_empty() {
            return Err(LoaderError::InvalidImportPath {
                path: raw.to_owned(),
                reason: "empty import path".to_owned(),
            });
        }
        if raw.contains('\\') || raw.chars().any(char::is_whitespace) {
            return Err(LoaderError::InvalidImportPath {
                path: raw.to_owned(),
                reason: "import path must not contain whitespace or backslashes".to_owned(),
            });
        }

        // Split trailing `:qualifier` if present.
        let (before_qual, qualifier, explicit_qualifier) = match raw.rfind(':') {
            Some(colon_idx) => {
                let q = &raw[colon_idx + 1..];
                if q.is_empty() {
                    return Err(LoaderError::InvalidImportPath {
                        path: raw.to_owned(),
                        reason: "empty package qualifier after ':'".to_owned(),
                    });
                }
                if q == "_" {
                    return Err(LoaderError::InvalidImportPath {
                        path: raw.to_owned(),
                        reason: "'_' is not a valid import path qualifier".to_owned(),
                    });
                }
                if !is_valid_cue_package_ident(q) {
                    return Err(LoaderError::InvalidImportPath {
                        path: raw.to_owned(),
                        reason: format!("invalid package qualifier '{q}'"),
                    });
                }
                (&raw[..colon_idx], Some(q.to_owned()), true)
            }
            None => (raw, None, false),
        };

        if before_qual.is_empty() {
            return Err(LoaderError::InvalidImportPath {
                path: raw.to_owned(),
                reason: "missing import path before ':'".to_owned(),
            });
        }

        // Split `@major` on the last path segment.
        let (path, major_version) = split_import_version(before_qual)?;
        if path.is_empty() || path.starts_with('/') || path.ends_with('/') || path.contains("//") {
            return Err(LoaderError::InvalidImportPath {
                path: raw.to_owned(),
                reason: "malformed path segments".to_owned(),
            });
        }

        Ok(Self {
            path: path.to_owned(),
            major_version: major_version.map(str::to_owned),
            qualifier,
            explicit_qualifier,
        })
    }

    /// Returns `true` if this path refers to a CUE standard library package
    /// (first path component contains no `.`, and path is not relative/absolute).
    #[inline]
    pub fn is_stdlib(&self) -> bool {
        if self.path.starts_with('.') || self.path.starts_with('/') {
            return false;
        }
        let first = self.path.split('/').next().unwrap_or("");
        !first.is_empty() && !first.contains('.')
    }

    /// Returns the effective CUE package name expected in the target directory.
    ///
    /// Uses the explicit `:qualifier` if specified, otherwise the last path
    /// segment (stripped of `@version`). Returns `None` if the inferred last
    /// segment contains a `.` or is not a valid CUE identifier (requiring an
    /// explicit `:pkg` qualifier per CUE rules).
    pub fn effective_package_name(&self) -> Option<&str> {
        if let Some(q) = &self.qualifier {
            return Some(q.as_str());
        }
        let last = self.path.rsplit('/').next()?;
        if last.contains('.') || !is_valid_cue_package_ident(last) {
            return None;
        }
        Some(last)
    }

    /// Returns a copy with `major_version` set.
    pub fn with_major_version(&self, major: impl Into<String>) -> Self {
        let mut cloned = self.clone();
        cloned.major_version = Some(major.into());
        cloned
    }

    /// Returns the canonical string form, dropping a redundant `:qualifier`
    /// when it matches the default last path segment.
    pub fn canonical_string(&self) -> String {
        let mut out = self.path.clone();
        if let Some(maj) = &self.major_version {
            out.push('@');
            out.push_str(maj);
        }
        if let Some(q) = &self.qualifier {
            let last = self.path.rsplit('/').next().unwrap_or("");
            if q != last {
                out.push(':');
                out.push_str(q);
            }
        }
        out
    }

    /// Returns the unqualified import path (`path[@major]`).
    pub fn unqualified(&self) -> String {
        match &self.major_version {
            Some(maj) => format!("{}@{}", self.path, maj),
            None => self.path.clone(),
        }
    }
}

impl fmt::Display for ImportPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_string())
    }
}

/// Returns `true` if `raw` is a local relative package reference (`.`, `..`, `./...`, `../...`).
#[inline]
pub fn is_local_relative_path(raw: &str) -> bool {
    raw == "."
        || raw == ".."
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with(".\\")
        || raw.starts_with("..\\")
}

/// Splits a module path with optional `@version` suffix (e.g. `"github.com/cuenv/cuenv@v0"`).
pub fn split_module_version(s: &str) -> (&str, Option<&str>) {
    let last_slash = s.rfind('/');
    if let Some(at_idx) = s.rfind('@')
        && last_slash.is_none_or(|slash| at_idx > slash)
    {
        return (&s[..at_idx], Some(&s[at_idx + 1..]));
    }
    (s, None)
}

fn split_import_version(s: &str) -> Result<(&str, Option<&str>), LoaderError> {
    let (base, ver) = split_module_version(s);
    if let Some(v) = ver {
        if !is_valid_major_version(v) {
            return Err(LoaderError::InvalidImportPath {
                path: s.to_owned(),
                reason: format!("invalid major version suffix '@{v}' (expected e.g. '@v0')"),
            });
        }
        return Ok((base, Some(v)));
    }
    Ok((base, None))
}

/// Checks whether `v` is a canonical major version like `v0`, `v1`, `v12` (no leading zeros).
pub fn is_valid_major_version(v: &str) -> bool {
    let Some(rest) = v.strip_prefix('v') else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    if rest == "0" {
        return true;
    }
    let bytes = rest.as_bytes();
    bytes[0] != b'0' && bytes.iter().all(u8::is_ascii_digit)
}

/// Extracts the major version prefix from a SemVer tag (e.g. `"v0.86.0"` -> `Some("v0")`).
pub fn semver_major(v: &str) -> Option<&str> {
    let rest = v.strip_prefix('v')?;
    let dot_pos = rest.find('.')?;
    let maj_digits = &rest[..dot_pos];
    if maj_digits.is_empty()
        || (maj_digits.len() > 1 && maj_digits.starts_with('0'))
        || !maj_digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(&v[..1 + dot_pos])
}

/// Validates a full SemVer string with leading `v` (`vMAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`).
pub fn is_valid_semver(v: &str) -> bool {
    parse_semver(v).is_some()
}

/// Compares two canonical CUE SemVer strings (`v0.86.0`, `v1.0.0-alpha.1`, etc.).
///
/// Falls back to lexical ordering if either string is not valid SemVer.
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(pa), Some(pb)) => pa.cmp(&pb),
        _ => a.cmp(b),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ParsedSemver<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PreIdent<'a>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PreIdent<'a> {
    Numeric(u64),
    Alpha(&'a str),
}

impl Ord for PreIdent<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ParsedSemver<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.prerelease.cmp(&other.prerelease),
            })
    }
}

impl PartialOrd for ParsedSemver<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver(v: &str) -> Option<ParsedSemver<'_>> {
    let rest = v.strip_prefix('v')?;
    // Strip optional +buildmetadata
    let core_pre = match rest.find('+') {
        Some(idx) => {
            let build = &rest[idx + 1..];
            if build.is_empty()
                || !build
                    .split('.')
                    .all(|seg| !seg.is_empty() && seg.bytes().all(is_pre_char))
            {
                return None;
            }
            &rest[..idx]
        }
        None => rest,
    };

    let (core, pre_str) = match core_pre.find('-') {
        Some(idx) => (&core_pre[..idx], Some(&core_pre[idx + 1..])),
        None => (core_pre, None),
    };

    let mut nums = core.split('.');
    let maj_s = nums.next()?;
    let min_s = nums.next()?;
    let pat_s = nums.next()?;
    if nums.next().is_some() {
        return None;
    }
    let major = parse_semver_num(maj_s)?;
    let minor = parse_semver_num(min_s)?;
    let patch = parse_semver_num(pat_s)?;

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_str {
        if pre.is_empty() {
            return None;
        }
        for seg in pre.split('.') {
            if seg.is_empty() || !seg.bytes().all(is_pre_char) {
                return None;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                let n = parse_semver_num(seg)?;
                prerelease.push(PreIdent::Numeric(n));
            } else {
                prerelease.push(PreIdent::Alpha(seg));
            }
        }
    }

    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn parse_semver_num(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<u64>().ok()
}

#[inline]
fn is_pre_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// Checks if `s` is a valid CUE package identifier (`[_$a-zA-Z][_$a-zA-Z0-9]*` or unicode letter/digit).
pub fn is_valid_cue_package_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first == '$' || first.is_alphabetic()) {
        return false;
    }
    chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
}

/// Lexically cleans a path (resolving `.` and `..` components without filesystem I/O).
pub fn clean_path(path: &Path) -> PathBuf {
    let mut is_abs = false;
    let mut stack: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                is_abs = true;
                stack.clear();
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = stack.last() {
                    if last == ".." {
                        stack.push("..".to_owned());
                    } else {
                        stack.pop();
                    }
                } else if !is_abs {
                    stack.push("..".to_owned());
                }
            }
            Component::Normal(seg) => {
                stack.push(seg.to_string_lossy().into_owned());
            }
            Component::Prefix(prefix) => {
                stack.push(prefix.as_os_str().to_string_lossy().into_owned());
            }
        }
    }

    if is_abs {
        let mut out = PathBuf::from("/");
        for seg in stack {
            out.push(seg);
        }
        out
    } else if stack.is_empty() {
        PathBuf::from(".")
    } else {
        let mut out = PathBuf::new();
        for seg in stack {
            out.push(seg);
        }
        out
    }
}

/// Resolves `target` relative to `base_dir` and lexically cleans the result.
pub fn resolve_path(base_dir: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        clean_path(target)
    } else {
        clean_path(&base_dir.join(target))
    }
}

/// Joins a slash-separated relative CUE sub-path onto `root`.
pub fn join_slash_subpath(root: &Path, subpath: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in subpath.split('/').filter(|s| !s.is_empty() && *s != ".") {
        out.push(seg);
    }
    clean_path(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_path_parsing_and_canonicalization() {
        let std_p = ImportPath::parse("encoding/json").unwrap();
        assert!(std_p.is_stdlib());
        assert_eq!(std_p.effective_package_name(), Some("json"));
        assert_eq!(std_p.canonical_string(), "encoding/json");

        let pkg = ImportPath::parse("github.com/cuenv/cuenv/schema").unwrap();
        assert!(!pkg.is_stdlib());
        assert_eq!(pkg.effective_package_name(), Some("schema"));

        let redundant = ImportPath::parse("github.com/cuenv/cuenv/schema:schema").unwrap();
        assert_eq!(redundant.canonical_string(), "github.com/cuenv/cuenv/schema");

        let tf = ImportPath::parse("registry.terraform.io/cloudflare/cloudflare:cloudflare_provider")
            .unwrap();
        assert_eq!(tf.effective_package_name(), Some("cloudflare_provider"));
        assert_eq!(
            tf.canonical_string(),
            "registry.terraform.io/cloudflare/cloudflare:cloudflare_provider"
        );

        let dotted = ImportPath::parse("example.com/foo.bar").unwrap();
        assert_eq!(dotted.effective_package_name(), None);

        let ver = ImportPath::parse("example.com/mod/sub@v1:custom").unwrap();
        assert_eq!(ver.major_version.as_deref(), Some("v1"));
        assert_eq!(ver.qualifier.as_deref(), Some("custom"));
        assert_eq!(ver.unqualified(), "example.com/mod/sub@v1");

        assert!(ImportPath::parse("example.com/foo:_").is_err());
        assert!(ImportPath::parse("").is_err());
    }

    #[test]
    fn semver_ordering_and_major() {
        assert_eq!(semver_major("v0.86.0"), Some("v0"));
        assert_eq!(semver_major("v12.0.1-alpha.1"), Some("v12"));
        assert!(is_valid_semver("v0.86.0"));
        assert!(is_valid_semver("v1.0.0-alpha.1+build.42"));
        assert!(!is_valid_semver("v01.0.0"));

        assert_eq!(compare_semver("v0.57.3", "v0.86.0"), Ordering::Less);
        assert_eq!(compare_semver("v1.0.0-alpha.1", "v1.0.0"), Ordering::Less);
        assert_eq!(
            compare_semver("v1.0.0-alpha.1", "v1.0.0-alpha.beta"),
            Ordering::Less
        );
    }

    #[test]
    fn lexical_path_cleaning() {
        assert_eq!(clean_path(Path::new("/a/b/../c/./")), PathBuf::from("/a/c"));
        assert_eq!(clean_path(Path::new("./a/b/..")), PathBuf::from("a"));
        assert_eq!(clean_path(Path::new(".")), PathBuf::from("."));
    }
}
