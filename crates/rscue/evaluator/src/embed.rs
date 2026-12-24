//! `@extern(embed)` and `@embed(...)` attribute parsing, file loading, and HIR injection.

use std::path::{Component, Path, PathBuf};

use rscue_core::{
    FileId, FileSystem, IdxRange, InMemorySourceMap, Interner, LabelKind, MaterializedValue,
    SourceFile, SourceMap, Span, decode_source,
};
use rscue_hir::{
    HirArena, HirBinaryOp, HirClause, HirDecl, HirExpr, HirExprId, HirField, HirFieldConjunct,
    HirInterpPart, HirPackageId, HirStruct, HirStructId,
};
use rscue_parser::FieldConstraint;
use rscue_parser::ast::{AstArena, AttrId, File};
use rscue_parser::visit::{AstVisitor, walk_file};
use rscue_stdlib::{json_fmt, yaml};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::error::EvalError;

/// Parsed `@embed(...)` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedSpec {
    /// Whether this embed loads a single file or a glob pattern.
    pub target: EmbedTarget,
    /// Optional explicit `type=...` override.
    pub kind: Option<String>,
    /// Whether `allowEmptyGlob` was passed.
    pub allow_empty_glob: bool,
}

/// Target of an `@embed(...)` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedTarget {
    /// `file=<path>`
    File(String),
    /// `glob=<pattern>`
    Glob(String),
}

/// Extracts all `file=` and `glob=` patterns from `@embed(...)` attributes in a parsed file.
#[must_use]
pub fn embed_patterns_in_ast(file: &File, arena: &AstArena) -> Vec<String> {
    let mut visitor = EmbedPatternCollector {
        patterns: Vec::new(),
    };
    walk_file(&mut visitor, arena, file);
    visitor.patterns
}

struct EmbedPatternCollector {
    patterns: Vec<String>,
}

impl AstVisitor for EmbedPatternCollector {
    fn visit_attr(&mut self, arena: &AstArena, id: AttrId) {
        let attr = arena.attr(id);
        let name = arena.interner().resolve_str(attr.name);
        if name != "embed" {
            return;
        }
        let body = arena.interner().resolve_str(attr.body);
        if let Some(spec) = parse_embed_body(body) {
            match spec.target {
                EmbedTarget::File(path) | EmbedTarget::Glob(path) => {
                    if !path.is_empty() {
                        self.patterns.push(path);
                    }
                }
            }
        }
    }
}

/// Parses the body of an `@embed(...)` attribute.
#[must_use]
pub fn parse_embed_body(body: &str) -> Option<EmbedSpec> {
    let mut file_val: Option<String> = None;
    let mut glob_val: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut allow_empty_glob = false;

    for raw_arg in split_attribute_arguments(body) {
        let arg = raw_arg.trim();
        if arg.is_empty() {
            continue;
        }
        if let Some((key, value)) = arg.split_once('=') {
            let key = key.trim();
            let value = unquote_attribute_value(value.trim());
            match key {
                "file" if !value.is_empty() => file_val = Some(value),
                "glob" if !value.is_empty() => glob_val = Some(value),
                "type" if !value.is_empty() => kind = Some(value),
                _ => {}
            }
        } else if arg == "allowEmptyGlob" {
            allow_empty_glob = true;
        }
    }

    let target = match (file_val, glob_val) {
        (Some(file), None) => EmbedTarget::File(file),
        (None, Some(glob)) => EmbedTarget::Glob(glob),
        _ => return None,
    };

    Some(EmbedSpec {
        target,
        kind,
        allow_empty_glob,
    })
}

/// Arguments for [`inject_embeds_in_package`].
pub struct InjectEmbedsInPackageArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    /// The `fs` argument.
    pub fs: &'a0 F,
    /// The `module_root` argument.
    pub module_root: &'a1 Path,
    /// The `source_map` argument.
    pub source_map: &'a2 InMemorySourceMap,
    /// The `hir` argument.
    pub hir: &'a3 mut HirArena,
    /// The `hir_pkg` argument.
    pub hir_pkg: HirPackageId,
}

/// Resolves and injects `@embed(...)` values into all fields of `hir_pkg`.
///
/// Mutates matching [`HirFieldConjunct`] and [`HirDynamicField`] values directly inside `hir`,
/// preserving all original source spans and line numbers.
///
/// # Errors
///
/// Returns an error if inject embeds in package fails.
pub fn inject_embeds_in_package<F: FileSystem>(
    InjectEmbedsInPackageArgs {
        fs,
        module_root,
        source_map,
        hir,
        hir_pkg,
    }: InjectEmbedsInPackageArgs<'_, '_, '_, '_, F>,
) -> Result<(), EvalError> {
    let pkg = hir.package(hir_pkg).clone();
    let mut file_embed_enabled: FxHashMap<FileId, bool> = FxHashMap::default();
    let module_ids: Vec<_> = hir.module_list(pkg.modules).to_vec();
    for mod_id in module_ids {
        let module = hir.module(mod_id);
        let file_id = module.file_id;
        let attrs: Vec<_> = hir.attr_list(module.attrs).to_vec();
        let has_extern = attrs.into_iter().any(|aid| {
            let attr = hir.attr(aid);
            hir.str(attr.name) == "extern" && hir.str(attr.body).trim() == "embed"
        });
        file_embed_enabled.insert(file_id, has_extern);
    }

    let mut injector = PackageEmbedInjector {
        fs,
        module_root,
        source_map,
        hir,
        file_embed_enabled,
        visited_structs: FxHashSet::default(),
        embedded_bytes: 0,
    };
    injector.visit_struct(pkg.root_struct)
}

/// The most one embedded file may hold.
const MAX_EMBED_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// The most the embedded files of one package may hold together.
const MAX_EMBED_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;

struct PackageEmbedInjector<'ctx, 'hir, F: FileSystem> {
    fs: &'ctx F,
    module_root: &'ctx Path,
    source_map: &'ctx InMemorySourceMap,
    hir: &'hir mut HirArena,
    file_embed_enabled: FxHashMap<FileId, bool>,
    visited_structs: FxHashSet<HirStructId>,
    /// Bytes read for this package's embeds so far.
    embedded_bytes: u64,
}

struct PackageEmbedInjectorResolveEmbedGlobArgs<'a0, 'a1, 'a2> {
    base_dir: &'a0 Path,
    pattern: &'a1 str,
    spec: &'a2 EmbedSpec,
    span: Span,
}

impl<F: FileSystem> PackageEmbedInjector<'_, '_, F> {
    fn visit_struct(&mut self, struct_id: HirStructId) -> Result<(), EvalError> {
        if !self.visited_structs.insert(struct_id) {
            return Ok(());
        }
        let st = self.hir.hir_struct(struct_id).clone();

        if !st.fields.is_empty() {
            let fields: Vec<_> = self.hir.field_list(st.fields).to_vec();
            for field_id in fields {
                let conjuncts_range = self.hir.field(field_id).conjuncts;
                for conjunct_id in conjuncts_range {
                    let conjunct = *self.hir.field_conjunct(conjunct_id);
                    if let Some((body, span)) = self.find_embed_attr(conjunct.attrs) {
                        let embedded_expr = self.resolve_embed(&body, span)?;
                        let merged = self.hir.alloc_expr(HirExpr::Binary {
                            op: HirBinaryOp::And,
                            lhs: conjunct.value,
                            rhs: embedded_expr,
                            span,
                        });
                        self.hir[conjunct_id].value = merged;
                    }
                    self.visit_expr(conjunct.value)?;
                }
            }
        }

        if !st.dynamic_fields.is_empty() {
            let dyn_fields: Vec<_> = self.hir.dynamic_field_list(st.dynamic_fields).to_vec();
            for df_id in dyn_fields {
                let df = self.hir.dynamic_field(df_id).clone();
                if let Some((body, span)) = self.find_embed_attr(df.attrs) {
                    let embedded_expr = self.resolve_embed(&body, span)?;
                    let merged = self.hir.alloc_expr(HirExpr::Binary {
                        op: HirBinaryOp::And,
                        lhs: df.value,
                        rhs: embedded_expr,
                        span,
                    });
                    self.hir[df_id].value = merged;
                }
                self.visit_expr(df.key)?;
                self.visit_expr(df.value)?;
            }
        }

        if !st.patterns.is_empty() {
            let patterns: Vec<_> = self.hir.pattern_list(st.patterns).to_vec();
            for pat_id in patterns {
                let pat = self.hir.pattern(pat_id).clone();
                self.visit_expr(pat.pattern)?;
                self.visit_expr(pat.value)?;
            }
        }

        if !st.lets.is_empty() {
            let lets: Vec<_> = self.hir.let_list(st.lets).to_vec();
            for let_id in lets {
                let let_val = self.hir.hir_let(let_id).value;
                self.visit_expr(let_val)?;
            }
        }

        if !st.embeddings.is_empty() {
            let embeddings: Vec<_> = self.hir.expr_list(st.embeddings).to_vec();
            for expr_id in embeddings {
                self.visit_expr(expr_id)?;
            }
        }

        if !st.comprehensions.is_empty() {
            let comprehensions: Vec<_> = self.hir.comprehension_list(st.comprehensions).to_vec();
            for comp_id in comprehensions {
                self.visit_comprehension(comp_id)?;
            }
        }

        Ok(())
    }

    fn find_embed_attr(&self, attrs: IdxRange<rscue_hir::HirAttrItemId>) -> Option<(String, Span)> {
        if attrs.is_empty() {
            return None;
        }
        for &aid in self.hir.attr_list(attrs) {
            let attr = self.hir.attr(aid);
            if self.hir.str(attr.name) == "embed" {
                return Some((self.hir.str(attr.body).to_owned(), attr.span));
            }
        }
        None
    }

    fn visit_comprehension(
        &mut self,
        comp_id: rscue_hir::HirComprehensionId,
    ) -> Result<(), EvalError> {
        let comp = self.hir.comprehension(comp_id).clone();
        if !comp.clauses.is_empty() {
            let clauses: Vec<_> = self.hir.clause_list(comp.clauses).to_vec();
            for clause_id in clauses {
                match self.hir.clause(clause_id).clone() {
                    HirClause::For { source, .. } => self.visit_expr(source)?,
                    HirClause::If { cond, .. } => self.visit_expr(cond)?,
                    HirClause::Let { value, .. } => self.visit_expr(value)?,
                    HirClause::Try { value, .. } => {
                        if let Some(expr_id) = value {
                            self.visit_expr(expr_id)?;
                        }
                    }
                }
            }
        }
        self.visit_expr(comp.body)?;
        if let Some(fallback) = comp.fallback {
            self.visit_expr(fallback.body)?;
        }
        Ok(())
    }

    fn visit_expr(&mut self, expr_id: HirExprId) -> Result<(), EvalError> {
        match self.hir.expr(expr_id).clone() {
            HirExpr::Struct { struct_id, .. } => self.visit_struct(struct_id),
            HirExpr::List {
                elems, ellipsis, ..
            } => {
                if !elems.is_empty() {
                    let items: Vec<_> = self.hir.expr_list(elems).to_vec();
                    for item in items {
                        self.visit_expr(item)?;
                    }
                }
                if let Some(ell) = ellipsis
                    && let Some(ty) = ell.ty
                {
                    self.visit_expr(ty)?;
                }
                Ok(())
            }
            HirExpr::Comprehension { comp_id, .. } => self.visit_comprehension(comp_id),
            HirExpr::Selector { base, .. }
            | HirExpr::Unary { expr: base, .. }
            | HirExpr::Bound { expr: base, .. }
            | HirExpr::PostfixOpen { expr: base, .. }
            | HirExpr::PostfixOptional { expr: base, .. }
            | HirExpr::ValueAlias { expr: base, .. } => self.visit_expr(base),
            HirExpr::Index { base, index, .. } => {
                self.visit_expr(base)?;
                self.visit_expr(index)
            }
            HirExpr::Slice {
                base, low, high, ..
            } => {
                self.visit_expr(base)?;
                if let Some(lo) = low {
                    self.visit_expr(lo)?;
                }
                if let Some(hi) = high {
                    self.visit_expr(hi)?;
                }
                Ok(())
            }
            HirExpr::Call { func, args, .. } => {
                self.visit_expr(func)?;
                if !args.is_empty() {
                    let arg_list: Vec<_> = self.hir.expr_list(args).to_vec();
                    for arg in arg_list {
                        self.visit_expr(arg)?;
                    }
                }
                Ok(())
            }
            HirExpr::Binary { lhs, rhs, .. } => {
                self.visit_expr(lhs)?;
                self.visit_expr(rhs)
            }
            HirExpr::Disjunction { arms, .. } => {
                if !arms.is_empty() {
                    let arm_list: Vec<_> = self.hir.disjunction_arms(arms).to_vec();
                    for arm in arm_list {
                        self.visit_expr(arm.expr)?;
                    }
                }
                Ok(())
            }
            HirExpr::Interpolate { parts, .. } => {
                if !parts.is_empty() {
                    let part_list: Vec<_> = self.hir.interp_parts(parts).to_vec();
                    for part in part_list {
                        if let HirInterpPart::Expr { expr, .. } = part {
                            self.visit_expr(expr)?;
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn resolve_embed(&mut self, body: &str, span: Span) -> Result<HirExprId, EvalError> {
        let enabled = self
            .file_embed_enabled
            .get(&span.file)
            .copied()
            .unwrap_or(false);
        if !enabled {
            return Err(EvalError::Embed(
                "cannot embed files when file does not declare @extern(embed)".to_owned(),
            ));
        }

        let Some(spec) = parse_embed_body(body) else {
            return Err(EvalError::Embed(format!(
                "invalid @embed attribute: @embed({body})"
            )));
        };

        let Some(source_file) = self.source_map.get_file(span.file) else {
            return Err(EvalError::Embed(
                "cannot resolve @embed source file path".to_owned(),
            ));
        };
        let cue_file_path = rscue_core::rawarg::path(source_file.path());
        let base_dir = cue_file_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(self.module_root);

        match &spec.target {
            EmbedTarget::File(rel_path) => {
                let target_path = resolve_embed_path(ResolveEmbedPathArgs {
                    fs: self.fs,
                    base_dir,
                    rel: rel_path,
                    module_root: self.module_root,
                })?;
                if self.fs.is_dir(&target_path) {
                    return Err(EvalError::Embed(format!(
                        "@embed file {rel_path:?} is a directory"
                    )));
                }
                let data = self.read_embedded(&target_path, rel_path)?;
                let effective_kind = infer_embed_kind(&target_path, spec.kind.as_deref())?;
                decode_embed_bytes(DecodeEmbedBytesArgs {
                    bytes: &data,
                    kind: effective_kind,
                    span,
                    hir: self.hir,
                })
            }
            EmbedTarget::Glob(pattern) => {
                self.resolve_embed_glob(PackageEmbedInjectorResolveEmbedGlobArgs {
                    base_dir,
                    pattern,
                    spec: &spec,
                    span,
                })
            }
        }
    }

    /// Read one embedded file, keeping every read inside the module.
    ///
    /// The path was checked lexically; this checks what it names on disk. The
    /// file is read through its resolved location, which must lie under the
    /// module root (a link into the module is fine, one out of it is not), must
    /// be a regular file, and counts against a per-file and a per-package
    /// byte limit before and while it is read.
    fn read_embedded(&mut self, path: &Path, label: &str) -> Result<Vec<u8>, EvalError> {
        let embed_error =
            |message: String| EvalError::Embed(format!("@embed {label:?}: {message}"));
        let physical = self
            .fs
            .canonicalize(path)
            .map_err(|error| embed_error(error.to_string()))?;
        let root = self
            .fs
            .canonicalize(self.module_root)
            .map_err(|error| embed_error(error.to_string()))?;
        if !physical.starts_with(&root) {
            return Err(embed_error("resolves outside the module root".to_owned()));
        }
        let len = match self.fs.symlink_metadata(&physical) {
            Ok(rscue_core::vfs::FileMetadata::File { len }) => len,
            Ok(_) => return Err(embed_error("is not a regular file".to_owned())),
            Err(error) => return Err(embed_error(error.to_string())),
        };
        if len > MAX_EMBED_FILE_BYTES {
            return Err(embed_error(format!(
                "is {len} bytes, over the {MAX_EMBED_FILE_BYTES} byte limit for one embedded file"
            )));
        }
        let total = self.embedded_bytes.saturating_add(len);
        if total > MAX_EMBED_PACKAGE_BYTES {
            return Err(embed_error(format!(
                "would bring the package's embedded files to {total} bytes, over the \
                 {MAX_EMBED_PACKAGE_BYTES} byte limit"
            )));
        }
        // Read one byte past the limit: a file that grew since it was measured
        // is refused, not truncated.
        let limit = usize::try_from(MAX_EMBED_FILE_BYTES.saturating_add(1)).unwrap_or(usize::MAX);
        let data = self
            .fs
            .read_bytes_limited(&physical, limit)
            .map_err(|error| embed_error(error.to_string()))?;
        let read = u64::try_from(data.len()).unwrap_or(u64::MAX);
        if read > MAX_EMBED_FILE_BYTES {
            return Err(embed_error(format!(
                "grew past the {MAX_EMBED_FILE_BYTES} byte limit while it was read"
            )));
        }
        self.embedded_bytes = self.embedded_bytes.saturating_add(read);
        Ok(data)
    }

    fn resolve_embed_glob(
        &mut self,
        PackageEmbedInjectorResolveEmbedGlobArgs {
            base_dir,
            pattern,
            spec,
            span,
        }: PackageEmbedInjectorResolveEmbedGlobArgs<'_, '_, '_>,
    ) -> Result<HirExprId, EvalError> {
        validate_relative_embed_spec(pattern)?;
        let normalized_pat = pattern.strip_prefix("./").unwrap_or(pattern);
        let pat_segs: Vec<&str> = normalized_pat
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if pat_segs.is_empty() || normalized_pat.ends_with('/') {
            return Err(EvalError::Embed(format!("invalid @embed glob {pattern:?}")));
        }
        for &seg in &pat_segs {
            validate_glob_segment(seg)?;
        }

        let mut matched: Vec<(String, PathBuf)> = Vec::new();
        if self.fs.is_dir(base_dir) {
            let mut rel_parts = Vec::new();
            walk_glob_dir(WalkGlobDirArgs {
                fs: self.fs,
                module_root: self.module_root,
                dir: base_dir,
                pat_segs: &pat_segs,
                rel_parts: &mut rel_parts,
                matched: &mut matched,
            })?;
        }
        matched.sort_by(|left, right| left.0.cmp(&right.0));

        if matched.is_empty() && !spec.allow_empty_glob {
            return Err(EvalError::Embed(format!(
                "@embed glob {pattern:?} matched no files"
            )));
        }

        let mut hir_fields = Vec::with_capacity(matched.len());
        let mut hir_decls = Vec::with_capacity(matched.len());
        for (rel_key, file_path) in matched {
            let data = self.read_embedded(&file_path, &rel_key)?;
            let effective_kind = infer_embed_kind(&file_path, spec.kind.as_deref())?;
            let val_expr = decode_embed_bytes(DecodeEmbedBytesArgs {
                bytes: &data,
                kind: effective_kind,
                span,
                hir: self.hir,
            })?;
            let label = self
                .hir
                .interner_mut()
                .intern_label(&rel_key, LabelKind::Regular, None);
            let conjuncts = self.hir.alloc_field_conjuncts([HirFieldConjunct {
                value: val_expr,
                constraint: FieldConstraint::None,
                attrs: IdxRange::empty(),
                module: None,
                span,
            }]);
            let conjunct_id = conjuncts.iter().next();
            let field_id = self.hir.alloc_field(HirField {
                label,
                binds_in_scope: false,
                constraint: FieldConstraint::None,
                conjuncts,
                attrs: IdxRange::empty(),
                span,
            });
            hir_fields.push(field_id);
            if let Some(cid) = conjunct_id {
                hir_decls.push(self.hir.alloc_decl(HirDecl::Field {
                    field: field_id,
                    conjunct: cid,
                }));
            }
        }

        let fields_range = self.hir.alloc_field_list(hir_fields);
        let decls_range = self.hir.alloc_decl_list(hir_decls);
        let struct_id = self.hir.alloc_struct(HirStruct {
            fields: fields_range,
            dynamic_fields: IdxRange::empty(),
            patterns: IdxRange::empty(),
            ellipses: IdxRange::empty(),
            lets: IdxRange::empty(),
            aliases: IdxRange::empty(),
            embeddings: IdxRange::empty(),
            comprehensions: IdxRange::empty(),
            attrs: IdxRange::empty(),
            decls: decls_range,
            closed_hash: false,
            has_ellipsis: false,
            span,
        });
        Ok(self.hir.alloc_expr(HirExpr::Struct { struct_id, span }))
    }
}

#[derive(Debug, Clone, Copy)]
enum EmbedKind {
    Json,
    Yaml,
    Jsonl,
    Text,
    Binary,
}

fn validate_relative_embed_spec(rel: &str) -> Result<(), EvalError> {
    if rel.is_empty() {
        return Err(EvalError::Embed("@embed path cannot be empty".to_owned()));
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(EvalError::Embed(format!(
            "@embed path {rel:?} must be relative"
        )));
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(EvalError::Embed(format!(
                "@embed path {rel:?} cannot contain parent directory references"
            )));
        }
    }
    Ok(())
}

struct ResolveEmbedPathArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    fs: &'a0 F,
    base_dir: &'a1 Path,
    rel: &'a2 str,
    module_root: &'a3 Path,
}

fn resolve_embed_path<F: FileSystem>(
    ResolveEmbedPathArgs {
        fs,
        base_dir,
        rel,
        module_root,
    }: ResolveEmbedPathArgs<'_, '_, '_, '_, F>,
) -> Result<PathBuf, EvalError> {
    validate_relative_embed_spec(rel)?;
    let full = lexical_normalize(&base_dir.join(rel));
    if module_relative(module_root, &full).is_none() {
        return Err(EvalError::Embed(format!(
            "@embed path {rel:?} escapes module root"
        )));
    }
    if crosses_nested_module(fs, base_dir, &full) {
        return Err(EvalError::Embed(format!(
            "@embed path {rel:?} crosses into another CUE module"
        )));
    }
    Ok(full)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(Component::Normal(_)) = parts.last() {
                    parts.pop();
                } else if !matches!(
                    parts.last(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    parts.push(component);
                }
            }
            _ => parts.push(component),
        }
    }
    parts.into_iter().collect()
}

fn module_relative(module_root: &Path, target: &Path) -> Option<PathBuf> {
    let root_norm = lexical_normalize(module_root);
    let target_norm = lexical_normalize(target);
    target_norm
        .strip_prefix(&root_norm)
        .ok()
        .map(Path::to_path_buf)
}

fn crosses_nested_module<F: FileSystem>(fs: &F, base_dir: &Path, target: &Path) -> bool {
    let base_norm = lexical_normalize(base_dir);
    let target_norm = lexical_normalize(target);
    let mut current = target_norm.parent().map(Path::to_path_buf);
    while let Some(dir) = current {
        if dir == base_norm || !dir.starts_with(&base_norm) {
            break;
        }
        if fs.exists(&dir.join("cue.mod")) {
            return true;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    false
}

fn infer_embed_kind(path: &Path, explicit: Option<&str>) -> Result<EmbedKind, EvalError> {
    if let Some(kind) = explicit {
        return match kind {
            "json" => Ok(EmbedKind::Json),
            "yaml" | "yml" => Ok(EmbedKind::Yaml),
            "jsonl" | "ndjson" => Ok(EmbedKind::Jsonl),
            "text" => Ok(EmbedKind::Text),
            "binary" => Ok(EmbedKind::Binary),
            other => Err(EvalError::Embed(format!(
                "unsupported @embed type {other:?}"
            ))),
        };
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("json") => Ok(EmbedKind::Json),
        Some("yaml" | "yml") => Ok(EmbedKind::Yaml),
        Some("jsonl" | "ndjson") => Ok(EmbedKind::Jsonl),
        Some("txt") => Ok(EmbedKind::Text),
        _ => Err(EvalError::Embed(format!(
            "cannot infer @embed file type for {}; specify type=text or type=binary",
            path.display()
        ))),
    }
}

struct DecodeEmbedBytesArgs<'a0, 'a1> {
    bytes: &'a0 [u8],
    kind: EmbedKind,
    span: Span,
    hir: &'a1 mut HirArena,
}

fn decode_embed_bytes(
    DecodeEmbedBytesArgs {
        bytes,
        kind,
        span,
        hir,
    }: DecodeEmbedBytesArgs<'_, '_>,
) -> Result<HirExprId, EvalError> {
    match kind {
        EmbedKind::Text => {
            let text = std::str::from_utf8(bytes).map_err(|e| {
                EvalError::Embed(format!("@embed text file is not valid UTF-8: {e}"))
            })?;
            let id = hir.intern_str(text);
            Ok(hir.alloc_expr(HirExpr::String { value: id, span }))
        }
        EmbedKind::Binary => {
            let byte_span = hir.alloc_bytes(bytes);
            Ok(hir.alloc_expr(HirExpr::Bytes {
                value: byte_span,
                span,
            }))
        }
        EmbedKind::Json => {
            let val = json_fmt::unmarshal_json(decode_source(bytes).as_bytes())
                .map_err(|e| EvalError::Embed(format!("@embed JSON parse error: {e}")))?;
            Ok(materialized_to_hir_expr(&val, span, hir))
        }
        EmbedKind::Yaml => {
            let val = yaml::unmarshal_yaml(decode_source(bytes).as_bytes())
                .map_err(|e| EvalError::Embed(format!("@embed YAML parse error: {e}")))?;
            Ok(materialized_to_hir_expr(&val, span, hir))
        }
        EmbedKind::Jsonl => {
            let val = json_fmt::unmarshal_json_stream(decode_source(bytes).as_bytes())
                .map_err(|e| EvalError::Embed(format!("@embed JSONL parse error: {e}")))?;
            Ok(materialized_to_hir_expr(&val, span, hir))
        }
    }
}

fn materialized_to_hir_expr(
    value: &MaterializedValue,
    span: Span,
    hir: &mut HirArena,
) -> HirExprId {
    match value {
        MaterializedValue::Null => hir.alloc_expr(HirExpr::Null(span)),
        MaterializedValue::Bool(Some(flag)) => hir.alloc_expr(HirExpr::Bool { value: *flag, span }),
        MaterializedValue::Int(Some(n)) => hir.alloc_expr(HirExpr::Int {
            value: n.clone(),
            span,
        }),
        MaterializedValue::Float(Some(f)) => hir.alloc_expr(HirExpr::Float {
            value: f.clone(),
            span,
        }),
        MaterializedValue::String(Some(s)) => {
            let id = hir.intern_str(s);
            hir.alloc_expr(HirExpr::String { value: id, span })
        }
        MaterializedValue::Bytes(Some(b)) => {
            let byte_span = hir.alloc_bytes(b);
            hir.alloc_expr(HirExpr::Bytes {
                value: byte_span,
                span,
            })
        }
        MaterializedValue::List(list) => {
            let elem_ids: Vec<HirExprId> = list
                .elements
                .iter()
                .map(|elem| materialized_to_hir_expr(elem, span, hir))
                .collect();
            let elems = hir.alloc_expr_list(elem_ids);
            hir.alloc_expr(HirExpr::List {
                elems,
                ellipsis: None,
                closed_hash: false,
                span,
            })
        }
        MaterializedValue::Struct(st) => {
            let mut fields = Vec::with_capacity(st.fields.len());
            let mut decls = Vec::with_capacity(st.fields.len());
            for (key, (_meta, child)) in &st.fields {
                let child_expr = materialized_to_hir_expr(child, span, hir);
                let label = hir
                    .interner_mut()
                    .intern_label(key, LabelKind::Regular, None);
                let conjuncts = hir.alloc_field_conjuncts([HirFieldConjunct {
                    value: child_expr,
                    constraint: FieldConstraint::None,
                    attrs: IdxRange::empty(),
                    module: None,
                    span,
                }]);
                let conjunct_id = conjuncts.iter().next();
                let field_id = hir.alloc_field(HirField {
                    label,
                    binds_in_scope: false,
                    constraint: FieldConstraint::None,
                    conjuncts,
                    attrs: IdxRange::empty(),
                    span,
                });
                fields.push(field_id);
                if let Some(cid) = conjunct_id {
                    decls.push(hir.alloc_decl(HirDecl::Field {
                        field: field_id,
                        conjunct: cid,
                    }));
                }
            }
            let fields_range = hir.alloc_field_list(fields);
            let decls_range = hir.alloc_decl_list(decls);
            let struct_id = hir.alloc_struct(HirStruct {
                fields: fields_range,
                dynamic_fields: IdxRange::empty(),
                patterns: IdxRange::empty(),
                ellipses: IdxRange::empty(),
                lets: IdxRange::empty(),
                aliases: IdxRange::empty(),
                embeddings: IdxRange::empty(),
                comprehensions: IdxRange::empty(),
                attrs: IdxRange::empty(),
                decls: decls_range,
                closed_hash: false,
                has_ellipsis: false,
                span,
            });
            hir.alloc_expr(HirExpr::Struct { struct_id, span })
        }
        _ => hir.alloc_expr(HirExpr::Bottom(span)),
    }
}

struct WalkGlobDirArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, F: FileSystem> {
    fs: &'a0 F,
    module_root: &'a1 Path,
    dir: &'a2 Path,
    pat_segs: &'a3 [&'a4 str],
    rel_parts: &'a5 mut Vec<String>,
    matched: &'a6 mut Vec<(String, PathBuf)>,
}

fn walk_glob_dir<F: FileSystem>(
    WalkGlobDirArgs {
        fs,
        module_root,
        dir,
        pat_segs,
        rel_parts,
        matched,
    }: WalkGlobDirArgs<'_, '_, '_, '_, '_, '_, '_, F>,
) -> Result<(), EvalError> {
    let entries = fs.read_dir(dir).map_err(|error| {
        EvalError::Embed(format!(
            "@embed glob directory read failed at {}: {error}",
            dir.display()
        ))
    })?;

    let depth = rel_parts.len();
    for entry in entries {
        if entry.file_name == "cue.mod" {
            continue;
        }
        if module_relative(module_root, &entry.path).is_none() {
            continue;
        }
        if entry.is_dir {
            if fs.exists(&entry.path.join("cue.mod")) {
                continue;
            }
            if !can_descend_glob(pat_segs, depth, &entry.file_name) {
                continue;
            }
            rel_parts.push(entry.file_name);
            walk_glob_dir(WalkGlobDirArgs {
                fs,
                module_root,
                dir: &entry.path,
                pat_segs,
                rel_parts,
                matched,
            })?;
            rel_parts.pop();
        } else if entry.is_file || (fs.exists(&entry.path) && !fs.is_dir(&entry.path)) {
            rel_parts.push(entry.file_name);
            let seg_refs: Vec<&str> = rel_parts.iter().map(String::as_str).collect();
            if match_glob_segments(pat_segs, &seg_refs) {
                matched.push((seg_refs.join("/"), entry.path));
            }
            rel_parts.pop();
        }
    }
    Ok(())
}

fn can_descend_glob(pat_segs: &[&str], depth: usize, dir_name: &str) -> bool {
    let prefix_end = depth.min(pat_segs.len().saturating_sub(1));
    if pat_segs[..=prefix_end].contains(&"**") {
        return true;
    }
    depth + 1 < pat_segs.len() && match_segment(pat_segs[depth], dir_name)
}

fn validate_glob_segment(seg: &str) -> Result<(), EvalError> {
    if seg == "**" {
        return Ok(());
    }
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let mut j = i + 1;
            if j < chars.len() && (chars[j] == '!' || chars[j] == '^') {
                j += 1;
            }
            if j < chars.len() && chars[j] == ']' {
                j += 1;
            }
            while j < chars.len() && chars[j] != ']' {
                j += 1;
            }
            if j >= chars.len() {
                return Err(EvalError::Embed(format!(
                    "unclosed character class in @embed glob segment {seg:?}"
                )));
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn match_glob_segments(mut pat: &[&str], path: &[&str]) -> bool {
    if pat.first() == Some(&"**") {
        while pat.first() == Some(&"**") {
            pat = &pat[1..];
        }
        if pat.is_empty() {
            return true;
        }
        return (0..=path.len()).any(|idx| match_glob_segments(pat, &path[idx..]));
    }
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&p), Some(&s)) => match_segment(p, s) && match_glob_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn match_segment(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    match_segment_chars(&p, &t)
}

#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn match_segment_chars(p: &[char], t: &[char]) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti])
                && matched
            {
                pi += next_pi;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, usize)> {
    let mut idx = 1usize;
    let mut negated = false;
    if idx < pat.len() && (pat[idx] == '!' || pat[idx] == '^') {
        negated = true;
        idx += 1;
    }
    let first_pos = idx;
    let mut matched = false;
    while idx < pat.len() {
        if pat[idx] == ']' && idx > first_pos {
            return Some((if negated { !matched } else { matched }, idx + 1));
        }
        let start = pat[idx];
        if idx + 2 < pat.len() && pat[idx + 1] == '-' && pat[idx + 2] != ']' {
            let end = pat[idx + 2];
            if start <= ch && ch <= end {
                matched = true;
            }
            idx += 3;
        } else {
            if ch == start {
                matched = true;
            }
            idx += 1;
        }
    }
    None
}

/// Splits a CUE attribute body at top-level commas outside strings and delimiters.
fn split_attribute_arguments(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'#' | b'"' | b'\'' => {
                index = end_of_cue_string(body, index);
            }
            b'[' | b'{' | b'(' => {
                depth += 1;
            }
            b']' | b'}' | b')' => {
                depth = depth.saturating_sub(1);
            }
            b',' if depth == 0 => {
                args.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    args.push(&body[start..]);
    args
}

fn end_of_cue_string(body: &str, start: usize) -> usize {
    let bytes = body.as_bytes();
    let mut hashes = 0usize;
    while start + hashes < bytes.len() && bytes[start + hashes] == b'#' {
        hashes += 1;
    }
    let open = start + hashes;
    if open >= bytes.len() || (bytes[open] != b'"' && bytes[open] != b'\'') {
        return start;
    }
    let quote = bytes[open] as char;
    let closing = format!("{quote}{}", "#".repeat(hashes));
    let mut pos = open + 1;
    while pos < bytes.len() {
        if hashes == 0 && bytes[pos] == b'\\' {
            pos += 2;
            continue;
        }
        // Compare bytes: `pos` may sit inside a multi-byte character.
        if bytes[pos..].starts_with(closing.as_bytes()) {
            return pos + closing.len() - 1;
        }
        pos += 1;
    }
    bytes.len().saturating_sub(1)
}

fn unquote_attribute_value(value: &str) -> String {
    if value.starts_with('"')
        && value.ends_with('"')
        && value.len() >= 2
        && let Ok(MaterializedValue::String(Some(unquoted))) =
            json_fmt::unmarshal_json(value.as_bytes())
    {
        return unquoted;
    }
    let trimmed_hashes = value.trim_start_matches('#');
    let hashes = value.len() - trimmed_hashes.len();
    if hashes > 0 && trimmed_hashes.starts_with('"') {
        let suffix = format!("\"{}", "#".repeat(hashes));
        if let Some(inner) = trimmed_hashes
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix(&suffix))
        {
            return inner.to_owned();
        }
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use rscue_core::MemoryFileSystem;
    use rscue_export::{Exporter, JsonExporter, JsonOptions};

    use crate::session::CueEvaluatorEvalFsArgs;
    use crate::{CueEvaluator, EvalOptions};
    use rscue_export::options::TrailingNewline;

    fn eval_json(fs: MemoryFileSystem, dir: &str) -> Result<String, crate::EvalError> {
        let evaluator = CueEvaluator::new();
        let out = evaluator.eval_fs(CueEvaluatorEvalFsArgs {
            fs,
            work_dir: std::path::Path::new(dir),
            targets: &[],
            options: &EvalOptions::default(),
        })?;
        if out.has_errors() {
            return Err(crate::EvalError::Embed(format!("{:?}", out.diagnostics)));
        }
        Ok(
            JsonExporter::new(JsonOptions::compact().with_trailing_newline(TrailingNewline::No))
                .export_to_string(&out.value)
                .expect("json export"),
        )
    }

    #[test]
    fn embed_single_files_json_yaml_jsonl_text_binary() {
        let fs = MemoryFileSystem::new()
            .with_file("/proj/cue.mod/module.cue", "module: \"example.com/proj\"\nlanguage: version: \"v0.18.0\"\n")
            .with_file(
                "/proj/main.cue",
                "@extern(embed)\npackage proj\n\nj: _ @embed(file=data/cfg.json)\ny: _ @embed(file=data/cfg.yaml)\nl: _ @embed(file=\"data/items.jsonl\")\nt: string @embed(file=\"notes.txt\")\nb: bytes @embed(file=raw.dat, type=binary)\n",
            )
            .with_file("/proj/data/cfg.json", r#"{"port": 8080, "ok": true}"#)
            .with_file("/proj/data/cfg.yaml", "name: api\ncount: 3\n")
            .with_file("/proj/data/items.jsonl", "{\"id\":1}\n{\"id\":2}\n")
            .with_file("/proj/notes.txt", "hello embed")
            .with_file("/proj/raw.dat", [0x01u8, 0x02, 0xff]);

        let json = eval_json(fs, "/proj").expect("embed eval succeeds");
        assert_eq!(
            json,
            r#"{"j":{"port":8080,"ok":true},"y":{"name":"api","count":3},"l":[{"id":1},{"id":2}],"t":"hello embed","b":"AQL/"}"#
        );
    }

    /// A quoted embed argument holding non-ASCII text, and an attribute that
    /// ends inside one, are read as text, not split mid-character.
    #[test]
    fn embed_quoted_unicode_file_names_do_not_panic() {
        let fs = MemoryFileSystem::new()
            .with_file("/proj/cue.mod/module.cue", "module: \"example.com/proj\"\nlanguage: version: \"v0.18.0\"\n")
            .with_file(
                "/proj/main.cue",
                "@extern(embed)\npackage proj\n\nt: string @embed(file=\"café.txt\")\nu: string @embed(file=\"naïve/ünï.txt\", type=text)\n",
            )
            .with_file("/proj/café.txt", "one")
            .with_file("/proj/naïve/ünï.txt", "two");

        let json = eval_json(fs, "/proj").expect("quoted Unicode names embed");
        assert_eq!(json, r#"{"t":"one","u":"two"}"#);
    }

    /// A module on the real file system under a fresh directory.
    #[cfg(unix)]
    struct DiskModule {
        root: std::path::PathBuf,
        outside: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl DiskModule {
        fn new(name: &str, main: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "rscue-embed-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let root = base.join("proj");
            let outside = base.join("outside");
            std::fs::create_dir_all(root.join("cue.mod")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(
                root.join("cue.mod/module.cue"),
                "module: \"example.com/proj\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .unwrap();
            std::fs::write(root.join("main.cue"), main).unwrap();
            Self { root, outside }
        }

        fn eval(&self) -> Result<String, String> {
            let evaluator = CueEvaluator::new();
            let out = evaluator
                .eval_fs(CueEvaluatorEvalFsArgs {
                    fs: rscue_core::OsFileSystem,
                    work_dir: &self.root,
                    targets: &[],
                    options: &EvalOptions::default(),
                })
                .map_err(|error| error.to_string())?;
            if out.has_errors() {
                return Err(format!("{:?}", out.diagnostics));
            }
            Ok(
                JsonExporter::new(
                    JsonOptions::compact().with_trailing_newline(TrailingNewline::No),
                )
                .export_to_string(&out.value)
                .expect("json export"),
            )
        }
    }

    #[cfg(unix)]
    impl Drop for DiskModule {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.root.parent().unwrap());
        }
    }

    #[cfg(unix)]
    #[test]
    fn embed_follows_a_link_that_stays_inside_the_module() {
        let module = DiskModule::new(
            "inside",
            "@extern(embed)\npackage proj\n\nt: string @embed(file=\"link.txt\")\n",
        );
        std::fs::write(module.root.join("real.txt"), "inside").unwrap();
        std::os::unix::fs::symlink("real.txt", module.root.join("link.txt")).unwrap();
        assert_eq!(module.eval().unwrap(), r#"{"t":"inside"}"#);
    }

    #[cfg(unix)]
    #[test]
    fn embed_refuses_a_link_that_leaves_the_module() {
        let module = DiskModule::new(
            "escape",
            "@extern(embed)\npackage proj\n\nt: string @embed(file=\"link.txt\")\n",
        );
        std::fs::write(module.outside.join("secret.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            module.outside.join("secret.txt"),
            module.root.join("link.txt"),
        )
        .unwrap();
        let error = module
            .eval()
            .expect_err("a link out of the module is refused");
        assert!(error.contains("outside the module root"), "{error}");
        assert!(!error.contains("outside\""), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn embed_refuses_a_path_through_a_linked_directory_that_leaves_the_module() {
        let module = DiskModule::new(
            "dirlink",
            "@extern(embed)\npackage proj\n\nt: string @embed(file=\"data/secret.txt\")\n",
        );
        std::fs::write(module.outside.join("secret.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(&module.outside, module.root.join("data")).unwrap();
        let error = module
            .eval()
            .expect_err("a linked directory out of the module");
        assert!(error.contains("outside the module root"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn embed_refuses_a_file_over_the_size_limit_without_reading_it() {
        let module = DiskModule::new(
            "big",
            "@extern(embed)\npackage proj\n\nt: string @embed(file=\"big.txt\")\n",
        );
        // Sparse: the length is real, the blocks are not.
        std::fs::File::create(module.root.join("big.txt"))
            .unwrap()
            .set_len(super::MAX_EMBED_FILE_BYTES + 1)
            .unwrap();
        let error = module.eval().expect_err("an oversized file is refused");
        assert!(error.contains("byte limit"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn embed_refuses_a_special_file() {
        let module = DiskModule::new(
            "special",
            "@extern(embed)\npackage proj\n\nt: string @embed(file=\"link\")\n",
        );
        // /dev/zero would read forever, and it is outside the module anyway.
        std::os::unix::fs::symlink("/dev/zero", module.root.join("link")).unwrap();
        assert!(module.eval().is_err());
    }

    #[test]
    fn splitting_attribute_arguments_never_cuts_a_character() {
        for body in [
            "file=\"café\"",
            "file=\"ünï",
            "file=#\"é\"#, type=text",
            "file='ü\\'",
            "é",
            "file=\"\\é\"",
        ] {
            // Every piece must be a valid slice of the body; the call must return.
            let pieces = super::split_attribute_arguments(body);
            assert!(pieces.iter().all(|piece| body.contains(piece)), "{body:?}");
        }
    }

    #[test]
    fn embed_globs_and_allow_empty_and_nested_module_exclusion() {
        let fs = MemoryFileSystem::new()
            .with_file("/proj/cue.mod/module.cue", "module: \"example.com/proj\"\nlanguage: version: \"v0.18.0\"\n")
            .with_file(
                "/proj/main.cue",
                "@extern(embed)\npackage proj\n\nflat: _ @embed(glob=\"files/*.json\")\nrec: _ @embed(glob=\"tree/**/*.json\")\nempty: _ @embed(glob=\"none/*.json\", allowEmptyGlob)\n",
            )
            .with_file("/proj/files/b.json", "2")
            .with_file("/proj/files/a.json", "1")
            .with_file("/proj/tree/top.json", "10")
            .with_file("/proj/tree/sub/deep.json", "20")
            .with_file("/proj/tree/nested/cue.mod/module.cue", "module: \"example.com/sub\"\n")
            .with_file("/proj/tree/nested/ignored.json", "999");

        let json = eval_json(fs, "/proj").expect("glob eval succeeds");
        assert_eq!(
            json,
            r#"{"flat":{"files/a.json":1,"files/b.json":2},"rec":{"tree/sub/deep.json":20,"tree/top.json":10},"empty":{}}"#
        );
    }

    #[test]
    fn embed_errors_on_missing_extern_or_empty_glob_or_parent_escape() {
        let fs_no_extern = MemoryFileSystem::new()
            .with_file("/proj/main.cue", "package proj\nx: _ @embed(file=a.json)\n")
            .with_file("/proj/a.json", "1");
        let err = eval_json(fs_no_extern, "/proj").unwrap_err().to_string();
        assert!(err.contains("@extern(embed)"), "got: {err}");

        let fs_empty_glob = MemoryFileSystem::new().with_file(
            "/proj/main.cue",
            "@extern(embed)\npackage proj\nx: _ @embed(glob=\"*.json\")\n",
        );
        let err = eval_json(fs_empty_glob, "/proj").unwrap_err().to_string();
        assert!(err.contains("matched no files"), "got: {err}");

        let fs_escape = MemoryFileSystem::new()
            .with_file("/proj/cue.mod/module.cue", "module: \"example.com/proj\"\n")
            .with_file(
                "/proj/main.cue",
                "@extern(embed)\npackage proj\nx: _ @embed(file=\"../secret.json\")\n",
            )
            .with_file("/secret.json", "1");
        let err = eval_json(fs_escape, "/proj").unwrap_err().to_string();
        assert!(err.contains("parent directory references"), "got: {err}");
    }
}
