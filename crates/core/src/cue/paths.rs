//! CUE path parsing and module-relative path formatting helpers.

use super::types::PackageScope;
use super::{CueEngineError, Result};
use rscue_core::{DiagnosticSink, FileId, Interner, Spanned, VecDiagnosticSink};
use rscue_parser::ast::{AstArena, Expr, ExprId, Selector};
use std::path::{Component, Path, PathBuf};

/// One selector in a parsed CUE path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSelector {
    /// A regular struct field label (including quoted labels).
    Field(String),
    /// A list index selector (`[0]`).
    Index(usize),
}

/// A parsed CUE path paired with the original caller text.
#[derive(Debug, Clone)]
pub struct ParsedCuePath {
    /// Original caller-supplied path text.
    pub text: String,
    /// Parsed selector chain.
    pub selectors: Vec<PathSelector>,
}

/// A projection path restricted to regular field labels only.
#[derive(Debug, Clone)]
pub struct ProjectionPath {
    /// Original caller-supplied path text.
    pub text: String,
    /// Regular field label chain.
    pub labels: Vec<String>,
}

/// Whether a CUE path parser accepts list indices in addition to regular fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectorAllowance {
    /// Regular fields and integer list indices (e.g. `concrete_paths`).
    FieldsAndIndices,
    /// Regular fields only (e.g. `export_paths`, `presence_paths`).
    RegularFieldsOnly,
}

/// Parse `concrete_paths` entries with CUE path syntax (`a.b`, `"quoted".c`, `a[0]`).
pub fn parse_concrete_paths(texts: &[String]) -> Result<Vec<ParsedCuePath>> {
    let mut paths = Vec::with_capacity(texts.len());
    for text in texts {
        if text.trim().is_empty() {
            return Err(CueEngineError::configuration(
                "concrete path must not be empty. concretePaths entries use CUE path syntax, \
                 for example \"config\" or \"config.database\"",
            ));
        }
        let selectors = parse_cue_path_selectors(text, SelectorAllowance::FieldsAndIndices)
            .map_err(|msg| {
                CueEngineError::configuration(format!(
                    "concrete path {text:?} is not a valid CUE path: {msg}. concretePaths entries \
                     use CUE path syntax, for example \"config\" or \"config.database\""
                ))
            })?;
        paths.push(ParsedCuePath {
            text: text.clone(),
            selectors,
        });
    }
    Ok(paths)
}

/// Parse `export_paths` or `presence_paths` entries (regular string labels only).
pub fn parse_projection_paths(option: &str, texts: &[String]) -> Result<Vec<ProjectionPath>> {
    let mut paths = Vec::with_capacity(texts.len());
    for text in texts {
        if text.trim().is_empty() {
            return Err(CueEngineError::configuration(format!(
                "{option} entries must not be empty. exportPaths and presencePaths entries use \
                 CUE path syntax with regular fields, for example \"name\" or \"config.database\""
            )));
        }
        let selectors = parse_cue_path_selectors(text, SelectorAllowance::RegularFieldsOnly)
            .map_err(|msg| {
                CueEngineError::configuration(format!(
                    "{option} entry {text:?} {msg}. exportPaths and presencePaths entries use CUE \
                     path syntax with regular fields, for example \"name\" or \"config.database\""
                ))
            })?;
        let labels = selectors
            .into_iter()
            .filter_map(|sel| match sel {
                PathSelector::Field(name) => Some(name),
                PathSelector::Index(_) => None,
            })
            .collect();
        paths.push(ProjectionPath {
            text: text.clone(),
            labels,
        });
    }
    Ok(paths)
}

/// Parse field paths for `instance_sources_with`.
pub fn parse_source_field_paths(texts: &[String]) -> Result<Vec<ParsedCuePath>> {
    let mut paths = Vec::with_capacity(texts.len());
    for text in texts {
        if text.trim().is_empty() {
            return Err(CueEngineError::configuration(format!(
                "Invalid field path {text:?}: path must not be empty"
            )));
        }
        let selectors = parse_cue_path_selectors(text, SelectorAllowance::FieldsAndIndices)
            .map_err(|msg| {
                CueEngineError::configuration(format!("Invalid field path {text:?}: {msg}"))
            })?;
        paths.push(ParsedCuePath {
            text: text.clone(),
            selectors,
        });
    }
    Ok(paths)
}

/// Whether a projection exports anything under `field`.
#[must_use]
pub fn exports_field(export_paths: &[ProjectionPath], field: &str) -> bool {
    if field.is_empty() {
        return false;
    }
    if export_paths.is_empty() {
        return true;
    }
    export_paths.iter().any(|projection| {
        projection
            .labels
            .first()
            .is_some_and(|first| first == field)
    })
}

/// Parse a CUE path expression into selectors by parsing `text` as a CUE expression.
fn parse_cue_path_selectors(
    text: &str,
    allowance: SelectorAllowance,
) -> std::result::Result<Vec<PathSelector>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_owned());
    }
    // Reject obvious trailing/leading/double dots before parsing.
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err("invalid path syntax".to_owned());
    }
    let mut diags = VecDiagnosticSink::new();
    let (expr_id, arena) = rscue_parser::parse_expr(FileId::DUMMY, trimmed, &mut diags);
    if diags.has_errors() {
        let message = diags
            .diagnostics()
            .first()
            .map_or_else(|| "syntax error".to_owned(), |d| d.message.clone());
        return Err(message);
    }
    // Make sure the whole trimmed string was consumed by checking the root span.
    let span = arena.expr(expr_id).span();
    if usize::try_from(span.end).unwrap_or(0) < trimmed.len() {
        return Err(format!("unexpected trailing tokens in {trimmed:?}"));
    }
    let mut parser = PathExprCollector {
        arena: &arena,
        allowance,
        out: Vec::new(),
    };
    parser.collect(expr_id)?;
    if parser.out.is_empty() {
        return Err("empty path".to_owned());
    }
    Ok(parser.out)
}

struct PathExprCollector<'arena> {
    arena: &'arena AstArena,
    allowance: SelectorAllowance,
    out: Vec<PathSelector>,
}

impl PathExprCollector<'_> {
    fn collect(&mut self, expr_id: ExprId) -> std::result::Result<(), String> {
        match self.arena.expr(expr_id) {
            Expr::Ident(ident) => {
                let name = self.arena.interner().resolve_str(ident.name);
                validate_label_name(name, self.allowance)?;
                self.out.push(PathSelector::Field(name.to_owned()));
                Ok(())
            }
            Expr::String(lit) => {
                let value = self.arena.interner().resolve_str(lit.value).to_owned();
                self.out.push(PathSelector::Field(value));
                Ok(())
            }
            Expr::Selector { base, sel, .. } => {
                self.collect(*base)?;
                let name = extract_selector_label(sel, self.arena, self.allowance)?;
                self.out.push(PathSelector::Field(name));
                Ok(())
            }
            Expr::Index { base, index, .. } => {
                self.collect(*base)?;
                match self.arena.expr(*index) {
                    Expr::String(lit) => {
                        let key = self.arena.interner().resolve_str(lit.value).to_owned();
                        self.out.push(PathSelector::Field(key));
                        Ok(())
                    }
                    Expr::Int(lit) => {
                        if self.allowance == SelectorAllowance::RegularFieldsOnly {
                            return Err(
                                "must name regular fields only (no list indices, definitions, \
                                 hidden fields or constraints)"
                                    .to_owned(),
                            );
                        }
                        let raw = self.arena.interner().resolve_str(lit.raw);
                        let parsed = raw
                            .parse::<usize>()
                            .map_err(|_| format!("invalid list index {raw:?}"))?;
                        self.out.push(PathSelector::Index(parsed));
                        Ok(())
                    }
                    _ => Err("index selector must be a literal integer or string".to_owned()),
                }
            }
            _ => Err(
                "must name regular fields only (no list indices, definitions, hidden fields or \
                 constraints)"
                    .to_owned(),
            ),
        }
    }
}

fn extract_selector_label(
    sel: &Selector,
    arena: &AstArena,
    allowance: SelectorAllowance,
) -> std::result::Result<String, String> {
    match sel {
        Selector::Ident(ident) => {
            let name = arena.interner().resolve_str(ident.name);
            validate_label_name(name, allowance)?;
            Ok(name.to_owned())
        }
        Selector::String(lit) => Ok(arena.interner().resolve_str(lit.value).to_owned()),
    }
}

fn validate_label_name(
    name: &str,
    allowance: SelectorAllowance,
) -> std::result::Result<(), String> {
    if name.starts_with('#') || name.starts_with('_') {
        if allowance == SelectorAllowance::RegularFieldsOnly {
            return Err(
                "must name regular fields only (no list indices, definitions, hidden fields or \
                 constraints)"
                    .to_owned(),
            );
        }
        return Err(format!(
            "definitions and hidden fields ({name}) are not supported in paths"
        ));
    }
    Ok(())
}

/// Normalize a path lexically without touching the filesystem.
#[must_use]
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component);
                }
            }
            other => normalized.push(other),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

/// Convert a possibly-relative path into an absolute lexically-normalized path.
pub fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(lexical_normalize(path));
    }
    let cwd = std::env::current_dir().map_err(|error| {
        CueEngineError::configuration(format!("Cannot resolve current directory: {error}"))
    })?;
    Ok(lexical_normalize(&cwd.join(path)))
}

/// Return `path` relative to `module_root` using `/` separators, or `None` if outside.
#[must_use]
pub fn module_relative(module_root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(module_root).ok()?;
    if relative.as_os_str().is_empty() {
        return Some(".".to_owned());
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(segment) => parts.push(segment.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        Some(".".to_owned())
    } else {
        Some(parts.join("/"))
    }
}

/// Return `directory` relative to `module_root` with `/` separators, falling back to `directory`.
#[must_use]
pub fn relative_slash_path(module_root: &Path, directory: &Path) -> String {
    module_relative(module_root, directory)
        .unwrap_or_else(|| directory.to_string_lossy().replace('\\', "/"))
}

/// Inputs for computing an instance key.
pub struct InstanceKeyInput<'input> {
    /// Module root directory.
    pub module_root: &'input Path,
    /// Instance directory.
    pub directory: &'input Path,
    /// Declared package name, if known.
    pub package_name: Option<&'input str>,
    /// Evaluation package scope.
    pub scope: PackageScope,
}

/// Compute the result key of an instance (`"<dir>"` or `"<dir>:<package>"`).
#[must_use]
pub fn instance_key(input: &InstanceKeyInput<'_>) -> String {
    let rel = relative_slash_path(input.module_root, input.directory);
    match (input.scope, input.package_name) {
        (PackageScope::All, Some(pkg)) if !pkg.is_empty() => format!("{rel}:{pkg}"),
        _ => rel,
    }
}

/// Format a `meta` map key (`"./field"` for `"."`, `"dir/field"` otherwise).
#[must_use]
pub fn make_meta_key(instance_path: &str, field_path: &str) -> String {
    if instance_path == "." {
        format!("./{field_path}")
    } else {
        format!("{instance_path}/{field_path}")
    }
}

/// Normalize a module-relative slash path for exclusion lookups.
#[must_use]
pub fn clean_slash_path(raw: &str) -> String {
    let normalized = lexical_normalize(Path::new(&raw.replace('\\', "/")));
    normalized.to_string_lossy().replace('\\', "/")
}

/// Strip `@vN` major version suffix from a module path.
#[must_use]
pub fn module_base_path(path: &str) -> &str {
    path.split_once("@v").map_or(path, |(base, _)| base)
}
