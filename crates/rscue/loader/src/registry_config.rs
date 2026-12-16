//! `CUE_REGISTRY` registry configuration, mirroring Go `cue`'s `modconfig` / `modresolve`.
//!
//! Accepted forms (`cue help registryconfig`):
//! - simple: `[prefix=]host[:port][/repo][+secure|+insecure]|none`, comma-separated (optionally `simple:`-prefixed)
//! - `file:<path>`: a registry configuration file (`moduleRegistries`, `defaultRegistry`)
//! - `inline:<cue>`: the same configuration given inline (CUE or JSON)

use std::collections::BTreeMap;
use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use rscue_core::{FileSystem, OsFileSystem, rawarg};
use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};

use crate::error::LoaderError;
use crate::modfile::{ModValue, parse_static_cue};
use crate::module::{check_path_without_version, go_quote};

/// OCI distribution-spec limit on repository name length.
const MAX_REPOSITORY_LEN: usize = 255;

/// Default CUE OCI registry host.
pub const DEFAULT_CUE_REGISTRY: &str = "registry.cue.works";

/// Resolved OCI registry location for a CUE module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryLocation {
    /// The scheme.
    pub scheme: &'static str,
    /// The host.
    pub host: String,
    /// The repository.
    pub repository: String,
    /// Tag for the requested version; for an empty version, the prefix shared by all version tags.
    pub tag: String,
}

impl RegistryLocation {
    /// Formats the OCI repository reference with an optional tag.
    #[must_use]
    pub fn reference(&self, tag: Option<&str>) -> String {
        let mut reference = if self.host.is_empty() {
            self.repository.clone()
        } else {
            format!("{}/{}", self.host, self.repository)
        };
        if let Some(tag) = tag {
            let _ = write!(reference, ":{tag}");
        }
        reference
    }
}

/// A registry host a configuration routes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryHost {
    /// `host[:port]`.
    pub name: String,
    /// Reached over plain HTTP.
    pub insecure: bool,
}

/// How a module path maps to a repository/tag within a registry (`pathEncoding`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PathEncoding {
    /// Repository is `repoPrefix/modulePath`, tag is the version.
    #[default]
    Path,
    /// Repository is `repoPrefix/hex(sha256(modulePath))`, tag is the version.
    HashAsRepo,
    /// Repository is `repoPrefix`, tag is `hex(sha256(modulePath))-version`.
    HashAsTag,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RegistryTarget {
    none: bool,
    host: String,
    repository: String,
    insecure: bool,
    path_encoding: PathEncoding,
    prefix_for_tags: String,
    strip_prefix: bool,
}

/// Parsed `CUE_REGISTRY` routing configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueRegistryConfig {
    /// Module path prefix routes, longest prefix first.
    module_registries: Vec<(String, RegistryTarget)>,
    default_registry: RegistryTarget,
}

impl Default for CueRegistryConfig {
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn default() -> Self {
        Self::parse(DEFAULT_CUE_REGISTRY).expect("default registry valid")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForDisplay {
    Yes,
    No,
}

impl CueRegistryConfig {
    /// Discovers configuration from `$CUE_REGISTRY`, falling back to `registry.cue.works`.
    ///
    /// # Errors
    ///
    /// Returns an error if from env fails.
    pub fn from_env() -> Result<Self, LoaderError> {
        match std::env::var("CUE_REGISTRY") {
            Ok(val) if !val.is_empty() => Self::parse(&val),
            _ => Ok(Self::default()),
        }
    }

    /// Parses a `CUE_REGISTRY` value: `file:<path>`, `inline:<cue>`, `simple:<spec>` or a bare simple spec.
    ///
    /// # Errors
    ///
    /// Returns an error if parse fails.
    pub fn parse(spec: &str) -> Result<Self, LoaderError> {
        match spec.split_once(':') {
            Some(("file", path)) => {
                let file = rawarg::path(path);
                let source = OsFileSystem
                    .read_to_string(&file)
                    .map_err(LoaderError::RegistryConfigFile)?;
                Self::parse_config(&source, path)
            }
            Some(("inline", source)) if rawarg::has_escaped_bytes(source) => Err(config_error(
                "invalid registry configuration file: illegal UTF-8 encoding",
            )),
            Some(("inline", source)) => Self::parse_config(source, "inline"),
            Some(("simple", rest)) => Self::parse_simple(rest),
            _ => Self::parse_simple(spec),
        }
    }

    /// Parses a registry configuration file body (CUE or JSON) as accepted by `file:` / `inline:`.
    ///
    /// Unlike Go `cue`, which evaluates the file as CUE, this accepts static data only (fields,
    /// structs, strings, bools, `a: b: c` shorthand): `rscue-loader` sits below the evaluator, and
    /// registry configs are plain data in practice. References, `let`, expressions and defaults are rejected.
    ///
    /// # Errors
    ///
    /// Returns an error if parse config fails.
    pub fn parse_config(source: &str, filename: &str) -> Result<Self, LoaderError> {
        let root = parse_static_cue(Path::new(filename), source).map_err(|e| match e {
            LoaderError::PlainDiagnostic(diagnostic) => match diagnostic
                .strip_prefix("invalid module file syntax: ")
                .and_then(|diagnostic| diagnostic.split_once(":\n"))
            {
                Some((message, _)) => {
                    config_error(format!("invalid registry configuration file: {message}"))
                }
                None => LoaderError::PlainDiagnostic(diagnostic),
            },
            LoaderError::InvalidModuleFile { message, .. } => config_error(format!(
                "invalid registry configuration file '{filename}': {message}"
            )),
            other => other,
        })?;
        let mut module_registries = Vec::new();
        let mut default_registry = None;
        for (key, value) in &root {
            match key.as_str() {
                "moduleRegistries" => {
                    for (prefix, reg) in expect_struct(value, key)? {
                        check_module_prefix(prefix)?;
                        let label = go_quote(prefix, '"');
                        let target = parse_registry_object(
                            reg,
                            &format!("moduleRegistries.{label}"),
                            &format!("invalid registry configuration in {label}"),
                        )?;
                        module_registries.push((prefix.clone(), target));
                    }
                }
                "defaultRegistry" => {
                    default_registry = Some(parse_registry_object(
                        value,
                        key,
                        "invalid default registry configuration",
                    )?);
                }
                other => return Err(not_allowed(other)),
            }
        }
        Self::build(module_registries, default_registry)
    }

    fn parse_simple(spec: &str) -> Result<Self, LoaderError> {
        Self::parse_simple_with_default(spec, Some(DEFAULT_CUE_REGISTRY))
    }

    /// Parses simple `CUE_REGISTRY` syntax (`[prefix=]registry,...`) with an optional catch-all
    /// registry for modules no prefix matches, like Go's `modresolve.ParseCUERegistry`. Without
    /// one, the spec must name its own catch-all (as `cue login <registry>` requires).
    ///
    /// # Errors
    ///
    /// Returns an error if parse simple with default fails.
    pub fn parse_simple_with_default(
        spec: &str,
        catch_all_default: Option<&str>,
    ) -> Result<Self, LoaderError> {
        let spec = match (spec, catch_all_default) {
            ("", Some(default)) => default,
            ("", None) => return Err(config_error("no catch-all registry or default")),
            _ => spec,
        };
        let mut module_registries: Vec<(String, RegistryTarget)> = Vec::new();
        let mut default_registry = None;
        for part in spec.split(',') {
            let (prefix, registry) = match part.split_once('=') {
                None if part.is_empty() => return Err(config_error("empty registry part")),
                None if default_registry.is_some() => {
                    return Err(config_error("duplicate catch-all registry"));
                }
                None => (None, part),
                Some(("", _)) => return Err(config_error("empty module prefix")),
                Some((_, "")) => return Err(config_error("empty registry reference")),
                Some((prefix, registry)) => {
                    check_module_prefix(prefix)?;
                    if module_registries.iter().any(|(p, _)| p == prefix) {
                        return Err(config_error(format!(
                            "duplicate module prefix {}",
                            go_quote(prefix, '"')
                        )));
                    }
                    (Some(prefix), registry)
                }
            };
            let target = parse_registry(registry).map_err(|e| {
                prefixed(e, &format!("invalid registry {}", go_quote(registry, '"')))
            })?;
            match prefix {
                Some(prefix) => module_registries.push((prefix.to_owned(), target)),
                None => default_registry = Some(target),
            }
        }
        let default_registry = match (default_registry, catch_all_default) {
            (Some(target), _) => target,
            (None, Some(default)) => parse_registry(default).map_err(|e| {
                prefixed(
                    e,
                    &format!("invalid catch-all registry {}", go_quote(default, '"')),
                )
            })?,
            (None, None) => return Err(config_error("no default catch-all registry provided")),
        };
        Self::build(module_registries, Some(default_registry))
    }

    fn build(
        mut module_registries: Vec<(String, RegistryTarget)>,
        default_registry: Option<RegistryTarget>,
    ) -> Result<Self, LoaderError> {
        let default_registry = match default_registry {
            Some(r) => r,
            None => parse_registry(DEFAULT_CUE_REGISTRY)?,
        };
        let mut hosts: FxHashMap<&str, bool> = FxHashMap::default();
        let registries = module_registries
            .iter()
            .map(|(_, r)| r)
            .chain([&default_registry])
            .filter(|r| !r.none);
        for reg in registries {
            if *hosts.entry(&reg.host).or_insert(reg.insecure) != reg.insecure {
                return Err(config_error(format!(
                    "registry host {} is specified both as secure and insecure",
                    go_quote(&reg.host, '"')
                )));
            }
        }
        module_registries.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(Self {
            module_registries,
            default_registry,
        })
    }

    /// Every host modules can resolve to, sorted by name (Go `Resolver.AllHosts`).
    #[must_use]
    pub fn hosts(&self) -> Vec<RegistryHost> {
        let mut hosts: Vec<RegistryHost> = std::iter::once(&self.default_registry)
            .chain(self.module_registries.iter().map(|(_, target)| target))
            .filter(|target| !target.none)
            .map(|target| RegistryHost {
                name: target.host.clone(),
                insecure: target.insecure,
            })
            .collect();
        hosts.sort_by(|a, b| a.name.cmp(&b.name));
        hosts.dedup_by(|a, b| a.name == b.name);
        hosts
    }

    /// Resolves `(base_module, version)` to an OCI registry location.
    ///
    /// Returns `None` for an empty module path or a matching `none` rule.
    /// With an empty `version`, the returned tag is the prefix shared by all of the module's version tags.
    #[must_use]
    pub fn resolve(&self, base_module: &str, version: &str) -> Option<RegistryLocation> {
        self.resolve_inner(base_module, version, ForDisplay::No)
    }

    /// Matches the reference printed by Go `cue mod resolve`, including the empty
    /// prefix separator for hashAsRepo. Use [Self::resolve] for registry requests.
    #[must_use]
    pub fn resolve_for_display(
        &self,
        base_module: &str,
        version: &str,
    ) -> Option<RegistryLocation> {
        self.resolve_inner(base_module, version, ForDisplay::Yes)
    }

    fn resolve_inner(
        &self,
        base_module: &str,
        version: &str,
        for_display: ForDisplay,
    ) -> Option<RegistryLocation> {
        let for_display = matches!(for_display, ForDisplay::Yes);
        if base_module.is_empty() {
            return None;
        }
        let (prefix, reg) = self
            .module_registries
            .iter()
            .find(|(prefix, _)| {
                base_module == prefix
                    || (base_module.starts_with(prefix.as_str())
                        && base_module.as_bytes().get(prefix.len()) == Some(&b'/'))
            })
            .map_or(("", &self.default_registry), |(p, r)| (p.as_str(), r));
        if reg.none {
            return None;
        }
        let hash = || hex::encode(Sha256::digest(rawarg::to_bytes(base_module)));
        let (repository, tag) = match reg.path_encoding {
            PathEncoding::Path => {
                let path = if reg.strip_prefix {
                    base_module[prefix.len()..].trim_start_matches('/')
                } else {
                    base_module
                };
                (
                    join_repo(&reg.repository, path),
                    format!("{}{version}", reg.prefix_for_tags),
                )
            }
            PathEncoding::HashAsRepo => (
                if for_display {
                    format!("{}/{}", reg.repository, hash())
                } else {
                    join_repo(&reg.repository, &hash())
                },
                format!("{}{version}", reg.prefix_for_tags),
            ),
            PathEncoding::HashAsTag => (
                reg.repository.clone(),
                format!("{}{}-{version}", reg.prefix_for_tags, hash()),
            ),
        };
        Some(RegistryLocation {
            scheme: if reg.insecure { "http" } else { "https" },
            host: reg.host.clone(),
            repository,
            tag,
        })
    }
}

/// Joins the nonempty repository path parts for path and hashAsRepo encoding.
fn join_repo(prefix: &str, path: &str) -> String {
    match (prefix.is_empty(), path.is_empty()) {
        (true, _) => path.to_owned(),
        (false, true) => prefix.to_owned(),
        (false, false) => format!("{prefix}/{path}"),
    }
}

/// Parses a `#registry` object (`registry!`, `pathEncoding?`, `prefixForTags?`, `stripPrefix?`).
fn parse_registry_object(
    value: &ModValue,
    field: &str,
    context: &str,
) -> Result<RegistryTarget, LoaderError> {
    let invalid_registry = |message| config_error(format!("{context}: {message}"));
    let mut registry = None;
    let mut path_encoding = PathEncoding::Path;
    let mut prefix_for_tags = String::new();
    let mut strip_prefix = false;
    for (key, v) in expect_struct(value, field)? {
        match (key.as_str(), v) {
            ("registry", ModValue::Str(s)) => registry = Some(s.as_str()),
            ("pathEncoding", ModValue::Str(s)) => {
                path_encoding = match s.as_str() {
                    "path" => PathEncoding::Path,
                    "hashAsRepo" => PathEncoding::HashAsRepo,
                    "hashAsTag" => PathEncoding::HashAsTag,
                    other => {
                        return Err(invalid_registry(format!(
                            "invalid pathEncoding {}",
                            go_quote(other, '"')
                        )));
                    }
                }
            }
            ("prefixForTags", ModValue::Str(s)) => {
                if !s.is_empty() && !is_valid_tag(s) {
                    return Err(invalid_registry(format!(
                        "invalid tag prefix {}",
                        go_quote(s, '"')
                    )));
                }
                prefix_for_tags.clone_from(s);
            }
            ("stripPrefix", ModValue::Bool(b)) => strip_prefix = *b,
            ("registry" | "pathEncoding" | "prefixForTags" | "stripPrefix", _) => {
                return Err(config_error(format!(
                    "{field}.{key}: conflicting value type"
                )));
            }
            (other, _) => return Err(not_allowed(&format!("{field}.{other}"))),
        }
    }
    let registry =
        registry.ok_or_else(|| config_error(format!("{field}.registry: field is required")))?;
    // Like Go, these invariants also apply to `none` (whose repository is empty).
    let mut target = parse_registry(registry).map_err(|error| prefixed(error, context))?;
    if strip_prefix {
        if path_encoding != PathEncoding::Path {
            return Err(invalid_registry(
                "cannot strip prefix unless using path encoding".to_owned(),
            ));
        }
        if target.repository.is_empty() {
            return Err(invalid_registry(
                "use of stripPrefix requires a non-empty repository within the registry".to_owned(),
            ));
        }
    }
    target.path_encoding = path_encoding;
    target.prefix_for_tags = prefix_for_tags;
    target.strip_prefix = strip_prefix;
    Ok(target)
}

/// Parses `host[:port][/repo][+secure|+insecure]` or `none`.
fn parse_registry(raw: &str) -> Result<RegistryTarget, LoaderError> {
    if raw == "none" {
        return Ok(RegistryTarget {
            none: true,
            ..RegistryTarget::default()
        });
    }
    let (addr, suffix) = match raw.rfind('+') {
        Some(i) if i > 0 => (&raw[..i], Some(&raw[i..])),
        _ => (raw, None),
    };
    let (host, repository) = addr.split_once('/').unwrap_or((addr, ""));
    if addr.contains('/') && rawarg::has_escaped_bytes(addr) {
        return Err(config_error(format!(
            "invalid reference syntax ({})",
            go_quote(addr, '"')
        )));
    }
    if !is_valid_host(host) {
        return Err(config_error(format!(
            "invalid host name {} in registry",
            go_quote(host, '"')
        )));
    }
    if repository.contains([':', '@']) {
        return Err(config_error("cannot have an associated tag or digest"));
    }
    if repository.len() > MAX_REPOSITORY_LEN {
        return Err(config_error("repository name too long"));
    }
    if addr.contains('/') && !is_valid_repository(repository) {
        return Err(config_error(format!(
            "invalid reference syntax ({})",
            go_quote(addr, '"')
        )));
    }
    let insecure = match suffix {
        Some("+insecure") => true,
        Some("+secure") => false,
        None => is_default_insecure_host(host),
        Some(other) => {
            return Err(config_error(format!(
                "unknown suffix ({}), need +insecure, +secure or no suffix)",
                go_quote(other, '"')
            )));
        }
    };
    Ok(RegistryTarget {
        host: host.to_owned(),
        repository: repository.to_owned(),
        insecure,
        ..RegistryTarget::default()
    })
}

/// Splits `host[:port]` / `[ipv6][:port]`; `None` if anything follows `]` other than `:port`.
fn split_host_port(host_port: &str) -> Option<(&str, Option<&str>)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        return match after {
            "" => Some((host, None)),
            _ => Some((host, Some(after.strip_prefix(':')?))),
        };
    }
    Some(match host_port.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    })
}

/// Go `ociref.IsValidHost`: a dotted domain or `[ipv6]`, optionally with `:port`; a
/// single-label name (e.g. `localhost`) needs a port.
fn is_valid_host(host_port: &str) -> bool {
    let Some((host, port)) = split_host_port(host_port) else {
        return false;
    };
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let host_ok = if host_port.starts_with('[') {
        !host.is_empty() && host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
    } else {
        (host.contains('.') || port.is_some())
            && host.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    port_ok && host_ok
}

fn is_default_insecure_host(host_port: &str) -> bool {
    split_host_port(host_port).is_some_and(|(host, _)| {
        host == "localhost"
            || host
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip == Ipv4Addr::LOCALHOST || ip == Ipv6Addr::LOCALHOST)
    })
}

/// OCI tag grammar: `[A-Za-z0-9_][A-Za-z0-9._-]{0,127}`.
pub(crate) fn is_valid_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_')
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// OCI repository name: `/`-separated `[a-z0-9]+((.|_|__|-+)[a-z0-9]+)*` components.
pub(crate) fn is_valid_repository(path: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    path.split('/').all(|component| {
        let bytes = component.as_bytes();
        if !bytes.first().is_some_and(|&b| alnum(b)) || !bytes.last().is_some_and(|&b| alnum(b)) {
            return false;
        }
        bytes
            .split(|&b| alnum(b))
            .filter(|sep| !sep.is_empty())
            .all(|sep| matches!(sep, b"." | b"_" | b"__") || sep.iter().all(|&b| b == b'-'))
    })
}

fn check_module_prefix(prefix: &str) -> Result<(), LoaderError> {
    check_path_without_version(prefix).map_err(|err| {
        config_error(format!(
            "invalid module path {}: {err}",
            go_quote(prefix, '"')
        ))
    })
}

fn expect_struct<'a>(
    value: &'a ModValue,
    field: &str,
) -> Result<&'a BTreeMap<String, ModValue>, LoaderError> {
    value
        .as_struct()
        .ok_or_else(|| config_error(format!("{field}: expected a struct")))
}

fn not_allowed(field: &str) -> LoaderError {
    config_error(format!(
        "invalid configuration file: {field}: field not allowed"
    ))
}

fn prefixed(err: LoaderError, context: &str) -> LoaderError {
    match err {
        LoaderError::RegistryError { message, .. } => config_error(format!("{context}: {message}")),
        other => other,
    }
}

fn config_error(message: impl Into<String>) -> LoaderError {
    LoaderError::registry_error(message)
}
