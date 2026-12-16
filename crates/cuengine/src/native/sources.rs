//! The files an instance is built from, and the packages it imports.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};

use rscue_core::{InMemorySourceMap, SourceFile, SourceMap, ValueKind, VecDiagnosticSink};
use rscue_evaluator::{CueEvaluator, EvalOptions, EvaluatedValue};
use rscue_loader::{
    DefaultCueLoader, LoadOptions, LoadResult, LoadedPackage, PackageLoader,
    PackageLoaderLoadArgsArgs,
};
use rscue_parser::ast::{
    AstArena, Decl, EmbeddingKind, Expr, ExprId, FieldId, FieldLabelKind, File as AstFile,
};

use super::export::export_lenient;
use super::paths::{CuePath, Lookup, lookup, parse_path};
use crate::error::{CueEngineError, Result};
use crate::module::{AncestorInstance, ImportedInstance, InstanceSources, SourcesRequest};

/// Lists the files the instance of `request.package_name` in `directory` is
/// built from and, when fields are requested, describes the packages it
/// imports.
pub fn instance_sources_with(
    module_root: &Path,
    directory: &Path,
    request: SourcesRequest<'_>,
) -> Result<InstanceSources> {
    if module_root.as_os_str().is_empty()
        || directory.as_os_str().is_empty()
        || request.package_name.is_empty()
    {
        return Err(CueEngineError::configuration(
            "Module root, directory and package name cannot be empty",
        ));
    }
    let mut paths = Vec::with_capacity(request.fields.len());
    for field in request.fields {
        let path = parse_path(field).map_err(|error| {
            CueEngineError::configuration(format!("Invalid field path {field:?}: {error}"))
        })?;
        paths.push(path);
    }
    let module_root = absolute(module_root)?;
    let directory = absolute(directory)?;

    let mut sources = InMemorySourceMap::new();
    let loaded = load(
        &directory,
        &[format!(".:{}", request.package_name)],
        &mut sources,
    )
    .map_err(|message| CueEngineError::cue_parse(&module_root, message))?;
    let Some(&root) = loaded.roots.first() else {
        return Err(CueEngineError::cue_parse(
            &module_root,
            format!(
                "No CUE package '{}' in {}",
                request.package_name,
                directory.display()
            ),
        ));
    };

    let mut collected = Collected::default();
    let graph = Graph::new(&loaded, root);
    for &index in &graph.reachable {
        collected.add(&loaded.packages[index], &module_root, &sources);
    }
    let mut result = InstanceSources {
        files: collected.files.into_iter().collect(),
        embeds: collected.embeds.into_iter().collect(),
        module: loaded.packages[root]
            .module_path
            .clone()
            .unwrap_or_default(),
        imports: Vec::new(),
    };
    if !paths.is_empty() {
        result.imports = Reader {
            module_root: &module_root,
            loaded: &loaded,
            graph: &graph,
            fields: request.fields,
            paths: &paths,
        }
        .imports(sources);
    }
    Ok(result)
}

/// An absolute path, without resolving links.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|error| {
        CueEngineError::configuration(format!(
            "Cannot resolve CUE path {}: {error}",
            path.display()
        ))
    })
}

/// Loads `arguments` from `directory`, naming the failure as the loader does.
fn load(
    directory: &Path,
    arguments: &[String],
    sources: &mut InMemorySourceMap,
) -> std::result::Result<LoadResult, String> {
    let mut diagnostics = VecDiagnosticSink::new();
    let refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
    DefaultCueLoader::default()
        .load_args(PackageLoaderLoadArgsArgs {
            working_dir: directory,
            args: &refs,
            options: &LoadOptions::default(),
            source_map: sources,
            diagnostics: &mut diagnostics,
        })
        .map_err(|error| error.to_string())
}

/// `path` relative to `module_root` with `/` separators, or `None` when it
/// lies outside the module.
fn module_relative(module_root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(module_root).ok()?;
    if relative
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return None;
    }
    let text = relative.to_string_lossy().replace('\\', "/");
    Some(if text.is_empty() {
        ".".to_owned()
    } else {
        text
    })
}

/// What an instance and its imports are built from.
#[derive(Default)]
struct Collected {
    files: BTreeSet<String>,
    embeds: BTreeSet<String>,
}

impl Collected {
    /// Adds the files of one package that lie inside the module, and what
    /// their `@embed` attributes read.
    fn add(&mut self, package: &LoadedPackage, module_root: &Path, sources: &InMemorySourceMap) {
        for file in &package.files {
            let Some(relative) = module_relative(module_root, &file.path) else {
                continue;
            };
            self.files.insert(relative);
            let Some(source) = sources.get_file(file.file_id) else {
                continue;
            };
            let mut sink = VecDiagnosticSink::new();
            let (parsed, arena) =
                rscue_parser::parse_file(file.file_id, source.source(), &mut sink);
            let base = file.path.parent().unwrap_or(module_root);
            for pattern in embed_patterns(&arena, &parsed) {
                // An @embed path is relative to the directory of its file.
                if let Some(relative) = module_relative(module_root, &base.join(pattern)) {
                    self.embeds.insert(relative);
                }
            }
        }
    }
}

/// The packages a root reaches, nearest first, and who imports each first.
struct Graph {
    /// Package indices in breadth-first order, the root first.
    reachable: Vec<usize>,
    /// For each package but the root, the package that imports it first.
    importer: HashMap<usize, usize>,
}

impl Graph {
    fn new(loaded: &LoadResult, root: usize) -> Self {
        let mut reachable = vec![root];
        let mut importer = HashMap::new();
        let mut seen: BTreeSet<usize> = BTreeSet::from([root]);
        let mut queue = VecDeque::from([root]);
        while let Some(index) = queue.pop_front() {
            for key in &loaded.packages[index].package_imports {
                let Some(&target) = loaded.by_key.get(key) else {
                    continue;
                };
                if seen.insert(target) {
                    importer.insert(target, index);
                    reachable.push(target);
                    queue.push_back(target);
                }
            }
        }
        Self {
            reachable,
            importer,
        }
    }
}

/// Reads requested fields from the packages an instance imports.
struct Reader<'a> {
    module_root: &'a Path,
    loaded: &'a LoadResult,
    graph: &'a Graph,
    fields: &'a [String],
    paths: &'a [CuePath],
}

impl Reader<'_> {
    /// One record per package the root imports, transitively, sorted by import
    /// path.
    fn imports(&self, sources: InMemorySourceMap) -> Vec<ImportedInstance> {
        let imported: Vec<usize> = self.graph.reachable.iter().skip(1).copied().collect();
        if imported.is_empty() {
            return Vec::new();
        }
        let values = self.evaluate(&imported, sources);
        let mut ancestors = AncestorReader::new(self);
        let mut records: Vec<ImportedInstance> = imported
            .iter()
            .zip(values)
            .map(|(&index, value)| {
                let package = &self.loaded.packages[index];
                ImportedInstance {
                    import_path: self.written_path(index),
                    imported_by: self
                        .graph
                        .importer
                        .get(&index)
                        .filter(|&&parent| parent != self.graph.reachable[0])
                        .map_or_default(|&parent| self.written_path(parent)),
                    directory: module_relative(self.module_root, &package.dir)
                        .unwrap_or_else(|| package.dir.to_string_lossy().into_owned()),
                    package: package.package_name.clone().unwrap_or_default(),
                    module: self.module_of(package),
                    fields: self.read(value.as_ref()),
                    ancestors: ancestors.of(package),
                }
            })
            .collect();
        records.sort_by(|left, right| left.import_path.cmp(&right.import_path));
        records
    }

    /// The module a package belongs to. A package vendored under the module's
    /// `cue.mod/{pkg,gen,usr}` is not part of the module, whichever module
    /// the loader read it with, so it names none.
    fn module_of(&self, package: &LoadedPackage) -> String {
        let vendored = module_relative(self.module_root, &package.dir).is_some_and(|relative| {
            let mut parts = relative.split('/');
            parts.next() == Some("cue.mod")
                && matches!(parts.next(), Some("pkg" | "gen" | "usr"))
        });
        if vendored {
            return String::new();
        }
        package.module_path.clone().unwrap_or_default()
    }

    /// The import path of a package as its importer wrote it: the smallest
    /// spelling, so that the result does not depend on the order of imports.
    fn written_path(&self, index: usize) -> String {
        let package = &self.loaded.packages[index];
        let Some(importer) = self.graph.importer.get(&index) else {
            return package.import_path.clone();
        };
        self.loaded.packages[*importer]
            .resolved_import_map
            .iter()
            .filter(|(_, key)| self.loaded.by_key.get(*key) == Some(&index))
            .map(|(written, _)| written.clone())
            .min()
            .unwrap_or_else(|| package.import_path.clone())
    }

    /// Evaluates the packages, each as a root of its own; `None` for one that
    /// cannot be evaluated at all.
    fn evaluate(
        &self,
        indices: &[usize],
        sources: InMemorySourceMap,
    ) -> Vec<Option<EvaluatedValue>> {
        let again = LoadResult {
            roots: indices.to_vec(),
            packages: self.loaded.packages.clone(),
            by_key: self.loaded.by_key.clone(),
        };
        match CueEvaluator::new().eval_loaded(&again, sources, &EvalOptions::default()) {
            Ok(output) => output
                .roots
                .into_iter()
                .map(|(_, value)| Some(value))
                .collect(),
            Err(_) => indices.iter().map(|_| None).collect(),
        }
    }

    /// Looks the requested fields up on `value`. A field that is absent,
    /// incomplete or in error is left out; a default is resolved.
    fn read(&self, value: Option<&EvaluatedValue>) -> BTreeMap<String, serde_json::Value> {
        read_fields(value, self.fields, self.paths)
    }
}

/// Looks the requested fields up on `value`.
fn read_fields(
    value: Option<&EvaluatedValue>,
    fields: &[String],
    paths: &[CuePath],
) -> BTreeMap<String, serde_json::Value> {
    let mut found = BTreeMap::new();
    let Some(value) = value else {
        return found;
    };
    for (name, path) in fields.iter().zip(paths) {
        let Lookup::Found(field) = lookup(value, path) else {
            continue;
        };
        let resolved = field.default_view().unwrap_or(field);
        if resolved.kind() == ValueKind::Bottom || !resolved.is_concrete() {
            continue;
        }
        let Ok(text) = export_lenient(resolved) else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_str(&text) {
            found.insert(name.clone(), parsed);
        }
    }
    found
}

/// Reads the fields of the instance of a package in the directories above it.
struct AncestorReader<'a, 'reader> {
    reader: &'reader Reader<'a>,
}

impl<'a, 'reader> AncestorReader<'a, 'reader> {
    fn new(reader: &'reader Reader<'a>) -> Self {
        Self { reader }
    }

    /// The fields of `package` in each directory above it that holds files of
    /// the package, nearest first.
    fn of(&mut self, package: &LoadedPackage) -> Vec<AncestorInstance> {
        let reader = self.reader;
        let mut directories: BTreeSet<PathBuf> = BTreeSet::new();
        for file in &package.files {
            let Some(directory) = file.path.parent() else {
                continue;
            };
            if directory == package.dir
                || module_relative(reader.module_root, directory).is_none()
                || !package.dir.starts_with(directory)
            {
                continue;
            }
            directories.insert(directory.to_path_buf());
        }
        // Nearest first: a deeper directory has a longer path.
        let mut ordered: Vec<PathBuf> = directories.into_iter().collect();
        ordered.sort_by_key(|directory| std::cmp::Reverse(directory.as_os_str().len()));
        let Some(name) = package.package_name.as_deref() else {
            return Vec::new();
        };
        ordered
            .into_iter()
            .map(|directory| AncestorInstance {
                directory: module_relative(reader.module_root, &directory).unwrap_or_default(),
                fields: self.directory_fields(&directory, name),
            })
            .collect()
    }

    /// The fields of the instance of `package` in `directory`; none when it
    /// cannot be loaded.
    fn directory_fields(
        &self,
        directory: &Path,
        package: &str,
    ) -> BTreeMap<String, serde_json::Value> {
        let mut sources = InMemorySourceMap::new();
        let Ok(loaded) = load(directory, &[format!(".:{package}")], &mut sources) else {
            return BTreeMap::new();
        };
        let Ok(output) = CueEvaluator::new().eval_loaded(&loaded, sources, &EvalOptions::default())
        else {
            return BTreeMap::new();
        };
        read_fields(
            output.roots.first().map(|(_, value)| value),
            self.reader.fields,
            self.reader.paths,
        )
    }
}

/// The `file=` paths and `glob=` patterns of the `@embed` attributes of a
/// file, as written.
fn embed_patterns(arena: &AstArena, file: &AstFile) -> Vec<String> {
    let mut attributes: Vec<(String, String)> = Vec::new();
    let mut attribute = |id| {
        let attr = arena.attr(id);
        attributes.push((
            arena.str(attr.name).to_owned(),
            arena.str(attr.body).to_owned(),
        ));
    };
    for &id in arena.attr_list(file.attrs) {
        attribute(id);
    }
    for &decl in arena.decl_list(file.decls) {
        collect_declaration(arena, decl, &mut attribute);
    }
    let mut patterns = Vec::new();
    for (name, body) in attributes {
        if name != "embed" {
            continue;
        }
        for argument in split_attribute_arguments(&body) {
            let Some((key, value)) = argument.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key != "file" && key != "glob" {
                continue;
            }
            let pattern = unquote_attribute_value(value.trim());
            if !pattern.is_empty() {
                patterns.push(pattern);
            }
        }
    }
    patterns
}

/// Visits the attributes of a declaration and of everything inside it.
fn collect_declaration(
    arena: &AstArena,
    decl: rscue_parser::ast::DeclId,
    attribute: &mut impl FnMut(rscue_parser::ast::AttrId),
) {
    match arena.decl(decl) {
        Decl::Attr(id) => attribute(*id),
        Decl::Field(field) => collect_field(arena, *field, attribute),
        Decl::Embedding(embedding) => {
            if let EmbeddingKind::Expr(expr) = &embedding.kind {
                collect_expression(arena, *expr, attribute);
            }
        }
        Decl::Let(binding) => collect_expression(arena, binding.value, attribute),
        _ => {}
    }
}

fn collect_field(
    arena: &AstArena,
    id: FieldId,
    attribute: &mut impl FnMut(rscue_parser::ast::AttrId),
) {
    let field = arena.field(id);
    for label in arena.field_labels(field.labels) {
        if let FieldLabelKind::Dynamic(expr) | FieldLabelKind::Pattern(expr) = label.kind {
            collect_expression(arena, expr, attribute);
        }
    }
    collect_expression(arena, field.value, attribute);
    for &item in arena.attr_list(field.attrs) {
        attribute(item);
    }
}

fn collect_expression(
    arena: &AstArena,
    id: ExprId,
    attribute: &mut impl FnMut(rscue_parser::ast::AttrId),
) {
    match arena.expr(id) {
        Expr::Struct(literal) => {
            for &decl in arena.decl_list(literal.decls) {
                collect_declaration(arena, decl, attribute);
            }
        }
        Expr::List(list) => {
            for &element in arena.expr_list(list.elems) {
                collect_expression(arena, element, attribute);
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_expression(arena, *lhs, attribute);
            collect_expression(arena, *rhs, attribute);
        }
        Expr::Paren { inner, .. } => collect_expression(arena, *inner, attribute),
        Expr::Unary { expr, .. } | Expr::Postfix { expr, .. } => {
            collect_expression(arena, *expr, attribute);
        }
        _ => {}
    }
}

/// Splits the body of an attribute at the commas that are not inside a quoted
/// string, as CUE does: a string may be raw (`#"..."#`), and commas inside
/// brackets, braces or parentheses do not separate arguments.
fn split_attribute_arguments(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut arguments = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'#' | b'"' | b'\'' => index = end_of_string(bytes, index),
            b'[' | b'{' | b'(' => depth += 1,
            b']' | b'}' | b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                arguments.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    arguments.push(&body[start..]);
    arguments
}

/// The index of the last byte of the string that starts at `index`, which may
/// be preceded by the `#`s of a raw string; `index` itself when no string
/// starts there.
fn end_of_string(body: &[u8], index: usize) -> usize {
    let hashes = body[index..]
        .iter()
        .take_while(|&&byte| byte == b'#')
        .count();
    let open = index + hashes;
    if open >= body.len() || (body[open] != b'"' && body[open] != b'\'') {
        return index;
    }
    let quote = body[open];
    let mut closing = vec![quote];
    closing.extend(std::iter::repeat_n(b'#', hashes));
    let mut position = open + 1;
    while position < body.len() {
        if hashes == 0 && body[position] == b'\\' {
            position += 2;
            continue;
        }
        if body[position..].starts_with(&closing) {
            return position + closing.len() - 1;
        }
        position += 1;
    }
    body.len() - 1
}

/// The value of an attribute argument, which may be written bare or as a CUE
/// string, raw strings included.
fn unquote_attribute_value(value: &str) -> String {
    rscue_parser::literal::unquote_string(value).unwrap_or_else(|_| value.to_owned())
}
