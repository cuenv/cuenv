//! Module file validation for the Go-compatible module commands.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rscue_core::{FileId, Span, Spanned, VecDiagnosticSink};
use rscue_parser::{AstArena, Decl, DeclId, EmbeddingKind, Expr, FieldLabelKind};

use super::{CueModFileParser, ModValue, ModuleFile, literal, parse_static_cue};
use crate::cueversion::{EARLIEST_LANGUAGE_VERSION, LANGUAGE_VERSION};
use crate::modload::TidyError;
use crate::module::{check_path_without_version, go_quote, new_version, split_package_version};
use crate::semver;

/// Ports modfile.ParseNonStrict for files that have not been published.
pub(crate) fn parse_non_strict(path: &Path, source: &str) -> Result<ModuleFile, TidyError> {
    let file = parse(path, source, "")?;
    init(&file, false).map_err(|err| format!("invalid module file {}: {err}", path.display()))?;
    Ok(file)
}

/// Ports modfile.Parse for module files fetched from a registry.
pub(crate) fn parse_strict(path: &Path, source: &str) -> Result<ModuleFile, TidyError> {
    let file = parse(path, source, "")?;
    init(&file, true).map_err(|err| format!("invalid module file {}: {err}", path.display()))?;
    Ok(file)
}

/// Ports modfile.ParseLocal, inheriting the published file's identity and
/// filling omitted versions and default markers for dependencies listed locally.
pub(crate) fn parse_local(
    path: &Path,
    source: &str,
    base: &ModuleFile,
) -> Result<ModuleFile, TidyError> {
    let language = base
        .language
        .as_ref()
        .map_or("", |lang| lang.version.as_str());
    let local = parse(path, source, language)?;
    let local_module = qualified_module(&local);
    let base_module = qualified_module(base);
    if !local_module.is_empty() && local_module != base_module {
        return Err(format!(
            "module path {} in {} does not match module path {} in module.cue",
            go_quote(&local_module, '"'),
            path.display(),
            go_quote(&base_module, '"')
        )
        .into());
    }
    let mut file = base.clone();
    file.deps = local.deps;
    for (key, dep) in &mut file.deps {
        if let Some(base_dep) = base.deps.get(key) {
            dep.default |= base_dep.default;
            if dep.v.is_none() {
                dep.v.clone_from(&base_dep.v);
            }
        }
        if dep.v.is_none() && dep.replace_with.is_none() {
            return Err(format!(
                "dependency {} in {} has no version and is not present in module.cue",
                go_quote(key, '"'),
                path.display()
            )
            .into());
        }
    }
    init(&file, false).map_err(|err| format!("invalid module file {}: {err}", path.display()))?;
    Ok(file)
}

/// Ports modfile.File.QualifiedModule without changing the package loader's
/// existing interpretation of an unqualified module path.
pub(crate) fn qualified_module(file: &ModuleFile) -> String {
    if file.module.is_empty() || file.module.contains('@') {
        file.module.clone()
    } else {
        format!("{}@v0", file.module)
    }
}

/// Ports the validation done by modfile.File.InitNonStrict.
/// Dependency versions and defaults are derived by modload requirements.
pub(crate) fn init_non_strict(file: &ModuleFile) -> Result<(), TidyError> {
    init(file, false).map_err(Into::into)
}

/// Ports language-version selection and validation from modfile.parse.
fn parse(path: &Path, source: &str, default_language: &str) -> Result<ModuleFile, TidyError> {
    let fields = parse_static_cue(path, source).map_err(|err| err.to_string())?;
    let doc = ModuleSource { path, source };
    let declared_version = fields
        .get("language")
        .and_then(ModValue::as_struct)
        .and_then(|lang| lang.get("version"))
        .and_then(ModValue::as_str);
    if declared_version == Some("") && !default_language.is_empty() {
        let pos = doc.location(&["language", "version"], true);
        return Err(format!(
            "language.version: invalid module file value: conflicting values {} and \"\":\n    1:20\n    {pos}",
            go_quote(default_language, '"')
        ).into());
    }
    let version = declared_version
        .filter(|v| !v.is_empty())
        .unwrap_or(default_language);
    let quoted = go_quote(version, '"');
    if version.is_empty() {
        return Err(TidyError::NoLanguageVersion(
            "no language version declared in module.cue".into(),
        ));
    }
    if !semver::is_valid(version) {
        return Err(format!(
            "language version {quoted} in module.cue is not valid semantic version"
        )
        .into());
    }
    if semver::compare(version, LANGUAGE_VERSION).is_gt() {
        return Err(format!(
            "language version {quoted} declared in module.cue is too new for current language version {}",
            go_quote(LANGUAGE_VERSION, '"')
        ).into());
    }
    if semver::compare(version, EARLIEST_LANGUAGE_VERSION).is_lt() {
        return Err(format!(
            "cannot find schema suitable for reading module file with language version {quoted}"
        )
        .into());
    }
    if fields.contains_key("source") && semver::compare(version, "v0.9.0-alpha.0").is_lt() {
        return Err("invalid module file: source: not allowed at this language version; need at least v0.9.0-alpha.0".to_owned().into());
    }
    let allows_replaces = semver::compare(version, "v0.17.0").is_ge();
    validate_schema(&doc, &fields, allows_replaces)?;
    let mut file = CueModFileParser::decode_fields(path, &fields).map_err(|err| err.to_string())?;
    for dep in file.deps.values_mut() {
        if dep.replace_with.as_deref() == Some("") {
            dep.replace_with = None;
        }
    }
    Ok(file)
}

/// Validates the closed fields and dependency constraints in modfile/schema.cue.
fn validate_schema(
    doc: &ModuleSource<'_>,
    fields: &BTreeMap<String, ModValue>,
    allows_replaces: bool,
) -> Result<(), TidyError> {
    doc.check_fields(
        fields,
        &[],
        &[
            "module",
            "language",
            "source",
            "description",
            "deps",
            "custom",
        ],
    )?;
    if let Some(language) = fields.get("language").and_then(ModValue::as_struct) {
        doc.check_fields(language, &["language"], &["version"])?;
    }
    if let Some(source) = fields.get("source").and_then(ModValue::as_struct) {
        doc.check_fields(source, &["source"], &["kind"])?;
        match source.get("kind") {
            Some(ModValue::Str(kind)) if matches!(kind.as_str(), "self" | "git") => {}
            Some(ModValue::Str(kind)) => {
                let position = doc.location(&["source", "kind"], true);
                let kind = go_quote(kind, '"');
                return Err(format!(
                    "source.kind: 2 errors in empty disjunction:\nsource.kind: conflicting values \"git\" and {kind}:\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:83:12\n    cuelang.org/go/mod/modfile/schema.cue:166:19\nsource.kind: conflicting values \"self\" and {kind}:\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:83:12\n    cuelang.org/go/mod/modfile/schema.cue:166:10"
                ).into());
            }
            None => return Err("source.kind: internal error: cannot decode into modFile struct: cannot convert non-concrete value \"self\" | \"git\":\n    cuelang.org/go/mod/modfile/schema.cue:166:3".to_owned().into()),
            Some(_) => {}
        }
    }
    for (key, dep) in fields
        .get("deps")
        .and_then(ModValue::as_struct)
        .into_iter()
        .flatten()
    {
        let Some(dep) = dep.as_struct() else { continue };
        doc.check_fields(dep, &["deps", key], &["v", "default", "replaceWith"])?;
        let key_label = literal::label(key);
        if dep.contains_key("replaceWith") && !allows_replaces {
            return Err(format!(
                "invalid module file: deps.{key_label}.replaceWith: not allowed at this language version; need at least v0.17.0"
            ).into());
        }
        let dep_field = format!("deps.{key_label}.v");
        match dep.get("v") {
            Some(ModValue::Null) => {
                let position = doc.location(&["deps", key, "v"], true);
                return Err(format!(
                    "{dep_field}: internal error: cannot decode into modFile struct: cannot use value null (type null) as string:\n    {position}"
                ).into());
            }
            Some(ModValue::Str(v)) if v.is_empty() => {
                let position = doc.location(&["deps", key, "v"], true);
                return Err(format!(
                    "{dep_field}: 2 errors in empty disjunction:\n{dep_field}: conflicting values \"\" and null (mismatched types string and null):\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:89:21\n    cuelang.org/go/mod/modfile/schema.cue:103:18\n{dep_field}: invalid value \"\" (out of bound =~\".\"):\n    cuelang.org/go/mod/modfile/schema.cue:131:12\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:103:8"
                ).into());
            }
            None if !allows_replaces => return Err(format!(
                "{dep_field}: internal error: cannot decode into modFile struct: cannot convert non-concrete value _ & (#Semver | null):\n    cuelang.org/go/mod/modfile/schema.cue:103:8"
            ).into()),
            _ => {}
        }
    }
    Ok(())
}

struct ModuleSource<'a> {
    path: &'a Path,
    source: &'a str,
}

impl ModuleSource<'_> {
    fn check_fields(
        &self,
        fields: &BTreeMap<String, ModValue>,
        prefix: &[&str],
        allowed: &[&str],
    ) -> Result<(), TidyError> {
        if let Some(key) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
            let parts = [prefix, &[key.as_str()]].concat();
            let pos = self.location(&parts, false);
            let field = parts
                .iter()
                .map(|key| literal::label(key))
                .collect::<Vec<_>>()
                .join(".");
            return Err(format!("{field}: field not allowed:\n    {pos}").into());
        }
        Ok(())
    }

    fn location(&self, field: &[&str], value: bool) -> String {
        let (parsed, arena) =
            rscue_parser::parse_file(FileId::new(0), self.source, &mut VecDiagnosticSink::new());
        let offset = field_span(&arena, arena.decl_list(parsed.decls), field, value)
            .map_or(0, |span| span.start as usize);
        let before = &self.source.as_bytes()[..offset];
        let line = before.iter().filter(|&&byte| byte == b'\n').count() + 1;
        let col = before
            .iter()
            .rev()
            .take_while(|&&byte| byte != b'\n')
            .count()
            + 1;
        format!("{}:{line}:{col}", self.path.display())
    }
}

fn field_span(arena: &AstArena, decls: &[DeclId], path: &[&str], value: bool) -> Option<Span> {
    for decl in decls {
        let (expr, remaining) = match arena.decl(*decl) {
            Decl::Embedding(embedding) => match embedding.kind {
                EmbeddingKind::Expr(expr) => (expr, path),
                EmbeddingKind::Comprehension(_) => continue,
            },
            Decl::Field(field) => {
                let field = arena.field(*field);
                let labels = arena.field_labels(field.labels);
                let matching = path
                    .iter()
                    .zip(labels)
                    .take_while(|(key, label)| {
                        let name = match label.kind {
                            FieldLabelKind::Ident(ident) => ident.name,
                            FieldLabelKind::String(text) => text.value,
                            _ => return false,
                        };
                        arena.str(name) == **key
                    })
                    .count();
                if matching == path.len() {
                    return Some(if value && matching == labels.len() {
                        arena.expr(field.value).span()
                    } else {
                        labels[matching - 1].span
                    });
                }
                if matching != labels.len() {
                    continue;
                }
                (field.value, &path[matching..])
            }
            _ => continue,
        };
        if let Expr::Struct(body) = arena.expr(expr)
            && let Some(span) = field_span(arena, arena.decl_list(body.decls), remaining, value)
        {
            return Some(span);
        }
    }
    None
}

/// Ports the validation in modfile.File.init.
fn init(file: &ModuleFile, strict: bool) -> Result<(), String> {
    let (main, major, has_major) = split_package_version(&file.module);
    if has_major {
        if semver::major(major) != major {
            return Err(format!(
                "module path {} should contain the major version only",
                file.module
            ));
        }
    } else if main.is_empty() {
        return Err("empty module path".into());
    } else {
        check_path_without_version(main)
            .map_err(|err| format!("module path {} is not valid: {err}", go_quote(main, '"')))?;
    }
    if let Some(language) = &file.language {
        if !semver::is_valid(&language.version) {
            return Err(format!(
                "language version {} is not well formed",
                go_quote(&language.version, '"')
            ));
        }
        if semver::canonical(&language.version) != language.version {
            return Err(format!(
                "language version {} is not canonical",
                language.version
            ));
        }
    }
    let mut defaults = BTreeSet::from([main.to_owned()]);
    for (key, dep) in &file.deps {
        let version = dep.v.as_deref().unwrap_or("");
        let module = new_version(key, version).map_err(|err| {
            format!(
                "cannot make version from module {}, version {}: {err}",
                go_quote(key, '"'),
                go_quote(version, '"')
            )
        })?;
        if strict && module.path() != key {
            return Err(format!("no major version in {}", go_quote(key, '"')));
        }
        if dep.default && !defaults.insert(module.base_path().to_owned()) {
            return Err(format!(
                "multiple default major versions found for {}",
                module.base_path()
            ));
        }
    }
    let major = if has_major { major } else { "v0" };
    new_version(&format!("{main}@{major}"), "").map_err(|err| err.to_string())?;
    Ok(())
}
