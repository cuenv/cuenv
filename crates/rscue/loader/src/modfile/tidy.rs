//! Module file validation for the Go-compatible module commands.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use rscue_core::{CueNumber, Span, Spanned, parse_cue_number};
use rscue_parser::{AstArena, Decl, DeclId, EmbeddingKind, Expr, FieldLabelKind};

use super::{
    CueModFileParser, ModFileError, ModFileParser, ModValue, ModuleFile, SourceKind, data, literal,
};
use crate::cueversion::{EARLIEST_LANGUAGE_VERSION, LANGUAGE_VERSION};
use crate::error::LoaderError;
use crate::modfile::data::DecodeArgs;
use crate::module::{check_path_without_version, go_quote, new_version, split_package_version};
use crate::semver;

impl ModFileParser for CueModFileParser {
    fn parse_mod_file(&self, path: &Path, source: &str) -> Result<ModuleFile, LoaderError> {
        let (parsed, arena) = data::validate(path, source)?;
        let root = data::decode(DecodeArgs {
            path,
            source,
            file: &parsed,
            arena: &arena,
        })?;
        let doc = ModuleSource::new(ModuleSourceNewArgs {
            path,
            source,
            parsed: &parsed,
            arena: &arena,
        });
        doc.validate_custom(&root)
            .map_err(|err| LoaderError::PlainDiagnostic(err.to_string()))?;
        Self::decode_fields(&doc, &root)
    }

    fn parse_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        parse_module_file(path, source, Strict::Yes)
    }

    fn parse_non_strict(&self, path: &Path, source: &str) -> Result<ModuleFile, ModFileError> {
        parse_module_file(path, source, Strict::No)
    }

    fn parse_local(
        &self,
        path: &Path,
        source: &str,
        base: &ModuleFile,
    ) -> Result<ModuleFile, ModFileError> {
        let language = base
            .language
            .as_ref()
            .map_or("", |lang| lang.version.as_str());
        let local = parse(path, source, language)?;
        let local_module = tidy_module_path(&local);
        let base_module = tidy_module_path(base);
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
        init_with_path(path, &file, Strict::No)?;
        Ok(file)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strict {
    Yes,
    No,
}

fn parse_module_file(
    path: &Path,
    source: &str,
    strict: Strict,
) -> Result<ModuleFile, ModFileError> {
    let strict = matches!(strict, Strict::Yes);
    let file = parse(path, source, "")?;
    init_with_path(path, &file, if strict { Strict::Yes } else { Strict::No })?;
    Ok(file)
}

fn init_with_path(path: &Path, file: &ModuleFile, strict: Strict) -> Result<(), ModFileError> {
    let strict = matches!(strict, Strict::Yes);
    init(file, if strict { Strict::Yes } else { Strict::No })
        .map_err(|err| format!("invalid module file {}: {err}", path.display()).into())
}

/// Returns the module path, defaulting an omitted major version to `@v0`.
pub fn tidy_module_path(file: &ModuleFile) -> String {
    if file.module.is_empty() || file.module.contains('@') {
        file.module.clone()
    } else {
        format!("{}@v0", file.module)
    }
}

/// Ports the validation done by modfile.File.InitNonStrict.
/// Dependency versions and defaults are derived by modload requirements.
pub fn init_non_strict(file: &ModuleFile) -> Result<(), ModFileError> {
    init(file, Strict::No).map_err(Into::into)
}

/// Validates a decoded module file for loading a published package.
pub fn validate_strict(path: &Path, file: &ModuleFile) -> Result<(), ModFileError> {
    init_with_path(path, file, Strict::Yes)
}

/// Go's modfile.Format parses its output before initializing it without a path prefix.
pub(super) fn validate_formatted(source: &str) -> Result<(), ModFileError> {
    let file = parse(Path::new("-"), source, "")?;
    init_non_strict(&file)
}

/// Ports language-version selection and validation from modfile.parse.
fn parse(path: &Path, source: &str, default_language: &str) -> Result<ModuleFile, ModFileError> {
    let (parsed, arena) = data::validate(path, source)?;
    let fields = data::decode(DecodeArgs {
        path,
        source,
        file: &parsed,
        arena: &arena,
    })?;
    let doc = ModuleSource::new(ModuleSourceNewArgs {
        path,
        source,
        parsed: &parsed,
        arena: &arena,
    });
    let mut declared_version = None;
    if let Some(language) = fields.get("language") {
        let language = language
            .as_struct()
            .ok_or_else(|| doc.language_type(&["language"], language, "struct"))?;
        if let Some(version) = language.get("version") {
            declared_version =
                Some(version.as_str().ok_or_else(|| {
                    doc.language_type(&["language", "version"], version, "string")
                })?);
        }
    }
    if declared_version == Some("") && !default_language.is_empty() {
        // Go sorts positions by filename, with absolute paths first.
        let pos = doc.location(&["language", "version"], Value::Yes);
        let positions = if path.is_absolute() {
            format!("{pos}\n    1:20")
        } else {
            format!("1:20\n    {pos}")
        };
        return Err(format!(
            "language.version: invalid module file value: conflicting values {} and \"\":\n    {positions}",
            go_quote(default_language, '"')
        ).into());
    }
    let version = declared_version
        .filter(|v| !v.is_empty())
        .unwrap_or(default_language);
    let quoted = go_quote(version, '"');
    if version.is_empty() {
        return Err(ModFileError::NoLanguageVersion(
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
    let allows_replaces = semver::compare(version, "v0.17.0").is_ge();
    if let Some(error) = doc.first_version_gate(
        &fields,
        version,
        if allows_replaces {
            AllowsReplaces::Yes
        } else {
            AllowsReplaces::No
        },
    ) {
        return Err(error.into());
    }
    validate_schema(ValidateSchemaArgs {
        doc: &doc,
        fields: &fields,
        allows_source: allows_source(version),
        allows_replaces,
    })?;
    let mut file = CueModFileParser::decode_fields(&doc, &fields)?;
    for dep in file.deps.values_mut() {
        if dep.replace_with.as_deref() == Some("") {
            dep.replace_with = None;
        }
    }
    Ok(file)
}

struct ValidateSchemaArgs<'a0, 'a1, 'a2> {
    doc: &'a0 ModuleSource<'a1>,
    fields: &'a2 BTreeMap<String, ModValue>,
    allows_source: bool,
    allows_replaces: bool,
}

/// Validates the closed fields and dependency constraints in modfile/schema.cue.
fn validate_schema(
    ValidateSchemaArgs {
        doc,
        fields,
        allows_source,
        allows_replaces,
    }: ValidateSchemaArgs<'_, '_, '_>,
) -> Result<(), ModFileError> {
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
    if let Some(value) = fields.get("module").filter(|v| v.as_str().is_none()) {
        return Err(doc.conflict(
            &["module"],
            value,
            &[
                ("string", "\"\"", &["72:22"]),
                ("string", "string", &["72:12", "128:12"]),
            ],
        ));
    }
    if let Some(value) = fields.get("description").filter(|v| v.as_str().is_none()) {
        return Err(doc.conflict(&["description"], value, &[("string", "string", &["86:17"])]));
    }
    doc.validate_custom(fields)?;
    if let Some(language) = fields.get("language").and_then(ModValue::as_struct) {
        doc.check_fields(language, &["language"], &["version"])?;
    }
    if let Some(source) = fields.get("source") {
        // Below v0.9.0-alpha.0 Go reports an invalid source together with its version gate.
        let gated = |error: ModFileError| {
            if allows_source {
                error
            } else {
                with_gate(WithGateArgs {
                    error,
                    field: "source",
                    need: "v0.9.0-alpha.0",
                    schema_pos: "50:18",
                })
            }
        };
        let source = source.as_struct().ok_or_else(|| {
            gated(doc.conflict(
                &["source"],
                source,
                &[("struct", "{kind!:(\"self\"|\"git\")}", &["83:12", "155:11"])],
            ))
        })?;
        let check_kind = || {
            match source.get("kind") {
            Some(ModValue::Str(kind)) => {
                doc.source_kind(kind).map(drop).map_err(|error| gated(error.into()))
            }
            None => Err("source.kind: internal error: cannot decode into modFile struct: cannot convert non-concrete value \"self\" | \"git\":\n    cuelang.org/go/mod/modfile/schema.cue:166:3".to_owned().into()),
            Some(value) => Err(gated(doc.conflict(&["source", "kind"], value, &[
                ("string", "\"git\"", &["83:12", "166:19"]),
                ("string", "\"self\"", &["83:12", "166:10"]),
            ]))),
        }
        };
        // A gated kind conflict outranks an unknown field, as Go's error ordering does.
        if !allows_source {
            check_kind()?;
        }
        doc.check_fields(source, &["source"], &["kind"])?;
        check_kind()?;
    }
    let Some(deps) = fields.get("deps") else {
        return Ok(());
    };
    let deps = deps.as_struct().ok_or_else(|| {
        doc.conflict(
            &["deps"],
            deps,
            &[("struct", "{[#Module]:#Dep}", &["89:10"])],
        )
    })?;
    for (key, dep) in deps {
        let dep = dep.as_struct().ok_or_else(|| {
            let constraint = if allows_replaces {
                ("struct", "{v?:(#Semver|null),default?:bool,replaceWith?:string}", &["89:21", "97:9"][..])
            } else {
                ("struct", "{replaceWith?:error(\"not allowed at this language version; need at least v0.17.0\"),v!:_}", &["61:15", "89:21"][..])
            };
            doc.conflict(&["deps", key], dep, &[constraint])
        })?;
        doc.check_fields(dep, &["deps", key], &["v", "default", "replaceWith"])?;
        let key_label = literal::label(key);
        if let Some(value) = dep
            .get("default")
            .filter(|v| !matches!(v, ModValue::Bool(_)))
        {
            return Err(doc.conflict(
                &["deps", key, "default"],
                value,
                &[("bool", "bool", &["89:21", "110:14"])],
            ));
        }
        if let Some(value) = dep.get("replaceWith").filter(|v| v.as_str().is_none()) {
            let error = doc.conflict(
                &["deps", key, "replaceWith"],
                value,
                &[("string", "string", &["89:21", "122:18"])],
            );
            return Err(if allows_replaces {
                error
            } else {
                with_gate(WithGateArgs {
                    error,
                    field: &format!("deps.{key_label}.replaceWith"),
                    need: "v0.17.0",
                    schema_pos: "62:17",
                })
            });
        }
        let dep_field = format!("deps.{key_label}.v");
        match dep.get("v") {
            Some(ModValue::Null) => {
                let position = doc.location(&["deps", key, "v"], Value::Yes);
                return Err(format!(
                    "{dep_field}: internal error: cannot decode into modFile struct: cannot use value null (type null) as string:\n    {position}"
                ).into());
            }
            Some(ModValue::Str(v)) if v.is_empty() => {
                let position = doc.location(&["deps", key, "v"], Value::Yes);
                return Err(format!(
                    "{dep_field}: 2 errors in empty disjunction:\n{dep_field}: conflicting values \"\" and null (mismatched types string and null):\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:89:21\n    cuelang.org/go/mod/modfile/schema.cue:103:18\n{dep_field}: invalid value \"\" (out of bound =~\".\"):\n    cuelang.org/go/mod/modfile/schema.cue:131:12\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:103:8"
                ).into());
            }
            None if !allows_replaces => return Err(format!(
                "{dep_field}: internal error: cannot decode into modFile struct: cannot convert non-concrete value _ & (#Semver | null):\n    cuelang.org/go/mod/modfile/schema.cue:103:8"
            ).into()),
            Some(value) if value.as_str().is_none() => {
                return Err(doc.conflict(&["deps", key, "v"], value, &[
                    ("string", "=~\".\"", &["89:21", "103:8", "131:12"]),
                    ("null", "null", &["89:21", "103:18"]),
                ]));
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) struct ModuleSource<'a> {
    pub(super) path: &'a Path,
    source: &'a str,
    arena: &'a AstArena,
    decls: &'a [DeclId],
}

struct ModuleSourceNewArgs<'a0, 'a> {
    path: &'a Path,
    source: &'a str,
    parsed: &'a0 rscue_parser::File,
    arena: &'a AstArena,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllowsReplaces {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Yes,
    No,
}

impl<'a> ModuleSource<'a> {
    fn new(
        ModuleSourceNewArgs {
            path,
            source,
            parsed,
            arena,
        }: ModuleSourceNewArgs<'_, 'a>,
    ) -> Self {
        Self {
            path,
            source,
            arena,
            decls: arena.decl_list(parsed.decls),
        }
    }

    pub(super) fn source_kind(&self, kind: &str) -> Result<SourceKind, String> {
        kind.parse().map_err(|_| {
            let position = self.location(&["source", "kind"], Value::Yes);
            let kind = go_quote(kind, '"');
            format!(
                "source.kind: 2 errors in empty disjunction:\nsource.kind: conflicting values \"git\" and {kind}:\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:83:12\n    cuelang.org/go/mod/modfile/schema.cue:166:19\nsource.kind: conflicting values \"self\" and {kind}:\n    {position}\n    cuelang.org/go/mod/modfile/schema.cue:83:12\n    cuelang.org/go/mod/modfile/schema.cue:166:10"
            )
        })
    }

    fn validate_custom(&self, fields: &BTreeMap<String, ModValue>) -> Result<(), ModFileError> {
        let Some(custom) = fields.get("custom") else {
            return Ok(());
        };
        let custom = custom.as_struct().ok_or_else(|| {
            self.conflict(
                &["custom"],
                custom,
                &[("struct", "{[(#Module|\"legacy\")]:{[_]:_}}", &["95:12"])],
            )
        })?;
        for (namespace, entry) in custom {
            if entry.as_struct().is_none() {
                return Err(self.conflict(
                    &["custom", namespace],
                    entry,
                    &[("struct", "{[_]:_}", &["95:34"])],
                ));
            }
        }
        Ok(())
    }

    fn conflict(
        &self,
        path: &[&str],
        value: &ModValue,
        constraints: &[(&str, &str, &[&str])],
    ) -> ModFileError {
        const SCHEMA_PATH: &str = "cuelang.org/go/mod/modfile/schema.cue";

        let field = display_path(path);
        let position = format!("\n    {}", self.location(path, Value::Yes));
        // Go sorts input positions by filename, with absolute paths first.
        let schema_first =
            !self.path.is_absolute() && self.path.to_string_lossy().as_ref() > SCHEMA_PATH;
        let (repr, kind) = value_for_diagnostic(value);
        let mut error = if constraints.len() > 1 {
            format!(
                "{field}: {} errors in empty disjunction:\n",
                constraints.len()
            )
        } else {
            String::new()
        };
        for (index, &(expected_kind, expected_value, schema_positions)) in
            constraints.iter().enumerate()
        {
            if index > 0 {
                error.push('\n');
            }
            let _ = write!(
                error,
                "{field}: conflicting values {repr} and {expected_value} (mismatched types {kind} and {expected_kind}):"
            );
            if !schema_first {
                error.push_str(&position);
            }
            for schema_pos in schema_positions {
                error.push_str("\n    ");
                error.push_str(SCHEMA_PATH);
                error.push(':');
                error.push_str(schema_pos);
            }
            if schema_first {
                error.push_str(&position);
            }
        }
        error.into()
    }

    fn language_type(&self, path: &[&str], value: &ModValue, expected: &str) -> ModFileError {
        let field = display_path(path);
        let position = self.location(path, Value::Yes);
        let (repr, kind) = value_for_diagnostic(value);
        format!("{field}: cannot determine language version: cannot use value {repr} (type {kind}) as {expected}:\n    {position}").into()
    }

    fn check_fields(
        &self,
        fields: &BTreeMap<String, ModValue>,
        prefix: &[&str],
        allowed: &[&str],
    ) -> Result<(), ModFileError> {
        if let Some(key) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
            let parts = [prefix, &[key.as_str()]].concat();
            let pos = self.location(&parts, Value::No);
            let field = display_path(&parts);
            return Err(format!("{field}: field not allowed:\n    {pos}").into());
        }
        Ok(())
    }

    /// The schema's `error(...)` version gates, which Go reports before any other
    /// schema error (`newCUEError`), taking the first in source order.
    fn first_version_gate(
        &self,
        fields: &BTreeMap<String, ModValue>,
        version: &str,
        allows_replaces: AllowsReplaces,
    ) -> Option<String> {
        let allows_replaces = matches!(allows_replaces, AllowsReplaces::Yes);
        let gate = |path: &[&str], need: &str| {
            let offset = field_span(FieldSpanArgs {
                arena: self.arena,
                decls: self.decls,
                path,
                value: false,
            })
            .map(|span| span.start);
            let field = display_path(path);
            (
                offset,
                format!(
                    "invalid module file: {field}: not allowed at this language version; need at least {need}"
                ),
            )
        };
        let mut gates = Vec::new();
        // An invalid source is a conflict as well, reported with the gate (see validate_schema).
        let valid_source = fields
            .get("source")
            .and_then(ModValue::as_struct)
            .is_some_and(|source| {
                source
                    .get("kind")
                    .is_none_or(|kind| matches!(kind.as_str(), Some("self" | "git")))
            });
        if valid_source && !allows_source(version) {
            gates.push(gate(&["source"], "v0.9.0-alpha.0"));
        }
        if !allows_replaces && let Some(deps) = fields.get("deps").and_then(ModValue::as_struct) {
            for (key, dep) in deps {
                // A non-string replaceWith is a conflict as well, which Go reports
                // together with the gate (see validate_schema).
                let replace = dep.as_struct().and_then(|dep| dep.get("replaceWith"));
                if replace.is_some_and(|value| value.as_str().is_some()) {
                    gates.push(gate(&["deps", key, "replaceWith"], "v0.17.0"));
                }
            }
        }
        gates
            .into_iter()
            .min_by_key(|(offset, _)| *offset)
            .map(|(_, message)| message)
    }

    fn location(&self, field: &[&str], value: Value) -> String {
        let value = matches!(value, Value::Yes);
        let offset = field_span(FieldSpanArgs {
            arena: self.arena,
            decls: self.decls,
            path: field,
            value,
        })
        .map_or(0, |span| span.start as usize);
        data::location(self.path, self.source, offset)
    }
}

fn allows_source(version: &str) -> bool {
    semver::compare(version, "v0.9.0-alpha.0").is_ge()
}

struct WithGateArgs<'a0, 'a1, 'a2> {
    error: ModFileError,
    field: &'a0 str,
    need: &'a1 str,
    schema_pos: &'a2 str,
}

/// A schema conflict on a field whose `error(...)` version gate also fails: Go then
/// reports both, the gate with its schema position.
fn with_gate(
    WithGateArgs {
        error,
        field,
        need,
        schema_pos,
    }: WithGateArgs<'_, '_, '_>,
) -> ModFileError {
    format!(
        "{error}\n{field}: not allowed at this language version; need at least {need}:\n    cuelang.org/go/mod/modfile/schema.cue:{schema_pos}"
    )
    .into()
}

fn display_path(path: &[&str]) -> String {
    path.iter()
        .map(|key| literal::label(key))
        .collect::<Vec<_>>()
        .join(".")
}

pub(super) fn value_for_diagnostic(value: &ModValue) -> (String, &'static str) {
    match value {
        ModValue::Str(text) => (go_quote(text, '"'), "string"),
        ModValue::Bytes(bytes) => (literal::bytes(bytes), "bytes"),
        ModValue::Number(number) => match parse_cue_number(number) {
            Ok(CueNumber::Int(value)) => (value.to_string(), "int"),
            _ => (number.clone(), "float"),
        },
        ModValue::Bool(value) => (value.to_string(), "bool"),
        ModValue::Null => ("null".into(), "null"),
        ModValue::Struct(fields) => {
            let fields = fields
                .iter()
                .map(|(key, value)| {
                    format!("{}:{}", literal::label(key), value_for_diagnostic(value).0)
                })
                .collect::<Vec<_>>()
                .join(",");
            (format!("{{{fields}}}"), "struct")
        }
        ModValue::List(items) => {
            let items = items
                .iter()
                .map(|value| value_for_diagnostic(value).0)
                .collect::<Vec<_>>()
                .join(",");
            (format!("[{items}]"), "list")
        }
        ModValue::Other => ("_|_".into(), "bottom"),
    }
}

struct FieldSpanArgs<'a0, 'a1, 'a2, 'a3> {
    arena: &'a0 AstArena,
    decls: &'a1 [DeclId],
    path: &'a2 [&'a3 str],
    value: bool,
}

fn field_span(
    FieldSpanArgs {
        arena,
        decls,
        path,
        value,
    }: FieldSpanArgs<'_, '_, '_, '_>,
) -> Option<Span> {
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
            && let Some(span) = field_span(FieldSpanArgs {
                arena,
                decls: arena.decl_list(body.decls),
                path: remaining,
                value,
            })
        {
            return Some(span);
        }
    }
    None
}

/// Ports the validation in modfile.File.init.
fn init(file: &ModuleFile, strict: Strict) -> Result<(), String> {
    let strict = matches!(strict, Strict::Yes);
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
