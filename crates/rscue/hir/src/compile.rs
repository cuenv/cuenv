//! AST-to-HIR lowering compiler with multi-file package compilation, shorthand
//! label desugaring, field conjunct merging, eager literal/number decoding,
//! and static-dispatch scope resolution.

use rscue_core::num::check_cue_decimal_range;
use rscue_core::{
    AttrTarget, BoundOp, CueNumber, DiagnosticSink, FxInterner, Idx, IdxRange, Interner, LabelId,
    LabelKind, PkgId, Span, Spanned, StrId, parse_cue_number,
};
use rscue_parser::ast::{self, AstArena};
use rscue_parser::literal;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::error::{
    E_DUPLICATE_BINDING, E_INVALID_ALIAS, E_INVALID_BINDING, E_INVALID_IMPORT, E_INVALID_LITERAL,
    E_INVALID_NUMBER, E_MISPLACED_DEFAULT, E_PACKAGE_MISMATCH, E_PATTERN_SELF_REF, E_UNBOUND_IDENT,
    E_UNKNOWN_RESERVED_IDENT, EmitErrorArgs, emit_error,
};
use crate::hir::{
    HirAlias, HirAliasId, HirAliasTarget, HirArena, HirAttr, HirAttrId, HirAttrItemId, HirBinaryOp,
    HirBinding, HirClause, HirClauseId, HirComprehension, HirComprehensionId, HirDecl, HirDeclId,
    HirDisjunctionArm, HirDynamicField, HirDynamicFieldId, HirEllipsis, HirEllipsisId, HirExpr,
    HirExprId, HirFallback, HirField, HirFieldConjunct, HirInterpPart, HirLet, HirLetId,
    HirListEllipsis, HirModule, HirModuleId, HirPackage, HirPackageId, HirPattern, HirPatternId,
    HirStruct, HirStructId, HirUnaryOp, ImportRef, ResolvedRef, UniverseSymbol,
};
use crate::scope::{
    CueScopeResolver, ScopeKind, ScopeResolver, ScopeResolverDeclareAliasArgs,
    ScopeResolverDeclareBinderAllowBlankArgs, ScopeResolverDeclareFieldArgs,
    ScopeResolverDeclareImportArgs, ScopeResolverDeclareLetArgs, ScopeResolverMarkFileFieldArgs,
};

/// A parsed CUE syntax tree paired with its owning [`AstArena`].
#[derive(Copy, Clone, Debug)]
pub struct ParsedFile<'a> {
    /// The file.
    pub file: &'a ast::File,
    /// The ast.
    pub ast: &'a AstArena,
}

impl<'a> ParsedFile<'a> {
    /// Pairs a parsed [`ast::File`] with its [`AstArena`].
    #[inline]
    #[must_use]
    pub const fn new(file: &'a ast::File, ast: &'a AstArena) -> Self {
        Self { file, ast }
    }
}

/// Configuration controlling HIR compilation and strictness.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CompilerConfig {
    /// When `true`, unresolved identifier references lower to [`HirExpr::Unresolved`]
    /// without emitting error diagnostics (useful when compiling single files from
    /// multi-file packages in isolation). When `false` (default), unresolved identifiers
    /// emit `E_UNBOUND_IDENT`.
    pub permissive_unresolved: bool,
    /// When `true` (default), enforce CUE's rule forbidding pattern `[expr]` constraints
    /// from referencing bindings declared in the immediately enclosing struct block.
    pub check_pattern_self_refs: bool,
}

impl Default for CompilerConfig {
    #[inline]
    fn default() -> Self {
        Self {
            permissive_unresolved: false,
            check_pattern_self_refs: true,
        }
    }
}

/// Arguments for [`compile_file`].
pub struct CompilerCompileFileArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    /// The `file` argument.
    pub file: &'a0 ast::File,
    /// The `ast` argument.
    pub ast: &'a1 AstArena,
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `hir` argument.
    pub hir: &'a2 mut HirArena,
    /// The `diags` argument.
    pub diags: &'a3 mut D,
}

/// Arguments for [`compile_package`].
pub struct CompilerCompilePackageArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    /// The `files` argument.
    pub files: &'a0 [ParsedFile<'a1>],
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `hir` argument.
    pub hir: &'a2 mut HirArena,
    /// The `diags` argument.
    pub diags: &'a3 mut D,
}

/// Arguments for [`compile_expr`].
pub struct CompilerCompileExprArgs<'a0, 'a1, 'a2, D: DiagnosticSink> {
    /// The `expr` argument.
    pub expr: ast::ExprId,
    /// The `ast` argument.
    pub ast: &'a0 AstArena,
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `hir` argument.
    pub hir: &'a1 mut HirArena,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Trait lowering CUE AST nodes into arena-allocated, scope-resolved HIR.
pub trait Compiler {
    /// Compiles a single parsed file into a [`HirPackageId`] under `pkg_id`.
    fn compile_file<D: DiagnosticSink>(
        &mut self,
        CompilerCompileFileArgs {
            file,
            ast,
            pkg_id,
            hir,
            diags,
        }: CompilerCompileFileArgs<'_, '_, '_, '_, D>,
    ) -> HirPackageId {
        let input = [ParsedFile::new(file, ast)];
        self.compile_package(CompilerCompilePackageArgs {
            files: &input,
            pkg_id,
            hir,
            diags,
        })
    }

    /// Compiles one or more parsed files sharing `pkg_id` into a [`HirPackageId`].
    fn compile_package<D: DiagnosticSink>(
        &mut self,
        args: CompilerCompilePackageArgs<'_, '_, '_, '_, D>,
    ) -> HirPackageId;

    /// Compiles a standalone AST expression into a [`HirExprId`] under universe scope.
    fn compile_expr<D: DiagnosticSink>(
        &mut self,
        args: CompilerCompileExprArgs<'_, '_, '_, D>,
    ) -> HirExprId;
}

/// Default AST-to-HIR compiler parameterized statically over any [`ScopeResolver`].
#[derive(Clone, Debug, Default)]
pub struct CueCompiler<R: ScopeResolver = CueScopeResolver> {
    config: CompilerConfig,
    resolver: R,
}

impl CueCompiler<CueScopeResolver> {
    /// Creates a [`CueCompiler`] with default configuration and [`CueScopeResolver`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: CompilerConfig::default(),
            resolver: CueScopeResolver::new(),
        }
    }

    /// Creates a [`CueCompiler`] with explicit [`CompilerConfig`].
    #[must_use]
    pub fn with_config(config: CompilerConfig) -> Self {
        Self {
            config,
            resolver: CueScopeResolver::new(),
        }
    }
}

impl<R: ScopeResolver> CueCompiler<R> {
    /// Creates a [`CueCompiler`] with explicit [`CompilerConfig`] and custom [`ScopeResolver`].
    pub fn with_resolver(config: CompilerConfig, resolver: R) -> Self {
        Self { config, resolver }
    }

    /// Returns the active [`CompilerConfig`].
    #[inline]
    pub const fn config(&self) -> CompilerConfig {
        self.config
    }

    /// Returns a reference to the underlying [`ScopeResolver`].
    #[inline]
    pub const fn resolver(&self) -> &R {
        &self.resolver
    }
}

#[derive(Copy, Clone)]
struct LowerCtx<'a> {
    ast: &'a AstArena,
    pkg_id: PkgId,
    module_id: Option<HirModuleId>,
    in_pattern_label: bool,
}

struct PendingField {
    label: LabelId,
    binds_in_scope: bool,
    constraint: ast::FieldConstraint,
    conjuncts: SmallVec<[HirFieldConjunct; 2]>,
    attrs: SmallVec<[HirAttrId; 4]>,
    attr_raw_seen: FxHashSet<StrId>,
    span: Span,
}

enum PendingDecl {
    Field {
        field_slot: usize,
        conjunct_idx: usize,
        module: Option<HirModuleId>,
    },
    DynamicField {
        id: HirDynamicFieldId,
        module: Option<HirModuleId>,
    },
    Pattern {
        id: HirPatternId,
        module: Option<HirModuleId>,
    },
    Ellipsis {
        id: HirEllipsisId,
        module: Option<HirModuleId>,
    },
    Let {
        id: HirLetId,
        module: Option<HirModuleId>,
    },
    Embedding {
        id: HirExprId,
        module: Option<HirModuleId>,
    },
    Comprehension {
        id: HirComprehensionId,
        module: Option<HirModuleId>,
    },
    Attr {
        id: HirAttrId,
        module: Option<HirModuleId>,
    },
    Bad {
        span: Span,
        module: Option<HirModuleId>,
    },
}

#[derive(Default)]
struct StructAccumulator {
    fields: Vec<PendingField>,
    field_map: FxHashMap<LabelId, usize>,
    dynamic_fields: SmallVec<[HirDynamicFieldId; 4]>,
    patterns: SmallVec<[HirPatternId; 4]>,
    ellipses: SmallVec<[HirEllipsisId; 2]>,
    lets: SmallVec<[HirLetId; 4]>,
    aliases: SmallVec<[HirAliasId; 4]>,
    embeddings: SmallVec<[HirExprId; 4]>,
    comprehensions: SmallVec<[HirComprehensionId; 4]>,
    attrs: SmallVec<[HirAttrId; 4]>,
    attr_raw_seen: FxHashSet<StrId>,
    decls: Vec<PendingDecl>,
    closed_hash: bool,
    has_ellipsis: bool,
}

struct StructAccumulatorPushConjunctArgs<'a0, 'a1> {
    field_slot: usize,
    conjunct: HirFieldConjunct,
    attr_ids: &'a0 [HirAttrId],
    module: Option<HirModuleId>,
    hir: &'a1 HirArena,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindsInScope {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedHash {
    Yes,
    No,
}

impl StructAccumulator {
    fn new(closed_hash: ClosedHash) -> Self {
        let closed_hash = matches!(closed_hash, ClosedHash::Yes);
        Self {
            closed_hash,
            ..Self::default()
        }
    }

    fn ensure_field(&mut self, label: LabelId, binds_in_scope: BindsInScope, span: Span) -> usize {
        let binds_in_scope = matches!(binds_in_scope, BindsInScope::Yes);
        if let Some(&idx) = self.field_map.get(&label) {
            let entry = &mut self.fields[idx];
            entry.binds_in_scope |= binds_in_scope;
            entry.span = entry.span.merge(span);
            idx
        } else {
            let idx = self.fields.len();
            self.field_map.insert(label, idx);
            self.fields.push(PendingField {
                label,
                binds_in_scope,
                constraint: ast::FieldConstraint::None,
                conjuncts: SmallVec::new(),
                attrs: SmallVec::new(),
                attr_raw_seen: FxHashSet::default(),
                span,
            });
            idx
        }
    }

    fn push_conjunct(
        &mut self,
        StructAccumulatorPushConjunctArgs {
            field_slot,
            conjunct,
            attr_ids,
            module,
            hir,
        }: StructAccumulatorPushConjunctArgs<'_, '_>,
    ) {
        let pf = &mut self.fields[field_slot];
        if pf.conjuncts.is_empty() {
            pf.constraint = conjunct.constraint;
        } else {
            pf.constraint = combine_constraints(pf.constraint, conjunct.constraint);
        }
        pf.span = pf.span.merge(conjunct.span);
        for &aid in attr_ids {
            let raw = hir.attr(aid).raw;
            if pf.attr_raw_seen.insert(raw) {
                pf.attrs.push(aid);
            }
        }
        let conjunct_idx = pf.conjuncts.len();
        pf.conjuncts.push(conjunct);
        self.decls.push(PendingDecl::Field {
            field_slot,
            conjunct_idx,
            module,
        });
    }

    fn push_struct_attr(&mut self, aid: HirAttrId, hir: &HirArena) {
        let raw = hir.attr(aid).raw;
        if self.attr_raw_seen.insert(raw) {
            self.attrs.push(aid);
        }
    }

    fn finalize(
        self,
        span: Span,
        hir: &mut HirArena,
        per_module_decls: Option<&mut FxHashMap<HirModuleId, Vec<HirDeclId>>>,
    ) -> HirStructId {
        let mut field_ids = Vec::with_capacity(self.fields.len());
        for pf in self.fields {
            let conjuncts = hir.alloc_field_conjuncts(pf.conjuncts);
            let attrs = hir.alloc_attr_list(pf.attrs);
            let fid = hir.alloc_field(HirField {
                label: pf.label,
                binds_in_scope: pf.binds_in_scope,
                constraint: pf.constraint,
                conjuncts,
                attrs,
                span: pf.span,
            });
            field_ids.push(fid);
        }

        let mut decl_ids = Vec::with_capacity(self.decls.len());
        let mut per_mod = per_module_decls;
        for pd in self.decls {
            let (decl, module) = match pd {
                PendingDecl::Field {
                    field_slot,
                    conjunct_idx,
                    module,
                } => {
                    let field = field_ids[field_slot];
                    let start = hir.field(field).conjuncts.start.index();
                    let conjunct = ast_conjunct_id(start + conjunct_idx);
                    (HirDecl::Field { field, conjunct }, module)
                }
                PendingDecl::DynamicField { id, module } => (HirDecl::DynamicField(id), module),
                PendingDecl::Pattern { id, module } => (HirDecl::Pattern(id), module),
                PendingDecl::Ellipsis { id, module } => (HirDecl::Ellipsis(id), module),
                PendingDecl::Let { id, module } => (HirDecl::Let(id), module),
                PendingDecl::Embedding { id, module } => (HirDecl::Embedding(id), module),
                PendingDecl::Comprehension { id, module } => (HirDecl::Comprehension(id), module),
                PendingDecl::Attr { id, module } => (HirDecl::Attr(id), module),
                PendingDecl::Bad { span, module } => (HirDecl::Bad(span), module),
            };
            let did = hir.alloc_decl(decl);
            decl_ids.push(did);
            if let (Some(mod_id), Some(map)) = (module, per_mod.as_deref_mut()) {
                map.entry(mod_id).or_default().push(did);
            }
        }

        let fields = hir.alloc_field_list(field_ids);
        let dynamic_fields = hir.alloc_dynamic_field_list(self.dynamic_fields);
        let patterns = hir.alloc_pattern_list(self.patterns);
        let ellipses = hir.alloc_ellipsis_list(self.ellipses);
        let lets = hir.alloc_let_list(self.lets);
        let aliases = hir.alloc_alias_list(self.aliases);
        let embeddings = hir.alloc_expr_list(self.embeddings);
        let comprehensions = hir.alloc_comprehension_list(self.comprehensions);
        let attrs = hir.alloc_attr_list(self.attrs);
        let decls = hir.alloc_decl_list(decl_ids);

        hir.alloc_struct(HirStruct {
            fields,
            dynamic_fields,
            patterns,
            ellipses,
            lets,
            aliases,
            embeddings,
            comprehensions,
            attrs,
            decls,
            closed_hash: self.closed_hash,
            has_ellipsis: self.has_ellipsis,
            span,
        })
    }
}

#[inline]
fn ast_conjunct_id(idx: usize) -> crate::hir::HirFieldConjunctId {
    crate::hir::HirFieldConjunctId::from_usize(idx)
}

#[inline]
const fn combine_constraints(
    a: ast::FieldConstraint,
    b: ast::FieldConstraint,
) -> ast::FieldConstraint {
    use ast::FieldConstraint::{None, Optional, Required};
    match (a, b) {
        (Required, _) | (_, Required) => Required,
        (None, _) | (_, None) => None,
        (Optional, Optional) => Optional,
    }
}

#[derive(Copy, Clone, Default)]
struct PredeclaredFieldAliases {
    prefix_or_label: Option<HirBinding>,
    value: Option<HirBinding>,
}

struct FieldHead<'a> {
    first: ast::FieldLabel,
    rest: &'a [ast::FieldLabel],
    leaf_value: ast::ExprId,
    leaf_attrs: IdxRange<ast::AttrItemId>,
    head_attrs_range: IdxRange<HirAttrItemId>,
    head_attrs_slice: &'a [HirAttrId],
    full_span: Span,
    field_aliases: PredeclaredFieldAliases,
}

struct PredeclaredScopeSlots {
    lets: FxHashMap<ast::DeclId, HirBinding>,
    field_aliases: FxHashMap<ast::DeclId, PredeclaredFieldAliases>,
}

impl PredeclaredScopeSlots {
    fn new() -> Self {
        Self {
            lets: FxHashMap::default(),
            field_aliases: FxHashMap::default(),
        }
    }
}

impl<R: ScopeResolver> Compiler for CueCompiler<R> {
    fn compile_package<D: DiagnosticSink>(
        &mut self,
        CompilerCompilePackageArgs {
            files,
            pkg_id,
            hir,
            diags,
        }: CompilerCompilePackageArgs<'_, '_, '_, '_, D>,
    ) -> HirPackageId {
        self.resolver.begin_package(pkg_id);

        let mut package_name: Option<StrId> = None;
        let mut pkg_span = Span::dummy();
        let mut root_acc = StructAccumulator::new(ClosedHash::No);

        // Pass 1: Determine package name & register all package-scoped top-level fields across all files.
        for pf in files {
            pkg_span = pkg_span.merge(pf.file.span);
            if let Some(pkg_clause) = &pf.file.package {
                let raw_name = pf.ast.str(pkg_clause.name.name);
                let name_id = hir.intern_str(raw_name);
                match package_name {
                    None => package_name = Some(name_id),
                    Some(prev) if prev != name_id => {
                        emit_error(EmitErrorArgs {
                            diags,
                            code: E_PACKAGE_MISMATCH,
                            span: pkg_clause.span,
                            message: format!(
                                "package name '{}' does not match earlier package '{}'",
                                raw_name,
                                hir.str(prev)
                            ),
                        });
                    }
                    Some(_) => {}
                }
            }

            for &decl_id in pf.ast.decl_list(pf.file.decls) {
                if let ast::Decl::Field(fid) = pf.ast.decl(decl_id) {
                    let field = pf.ast.field(*fid);
                    let labels = pf.ast.field_labels(field.labels);
                    if let Some(first) = labels.first() {
                        match first.kind {
                            ast::FieldLabelKind::Ident(ident) => {
                                let name_str = pf.ast.str(ident.name);
                                if name_str != "_" {
                                    let label = intern_field_ident_label(
                                        name_str,
                                        pkg_id,
                                        hir.interner_mut(),
                                    );
                                    let binds = !matches!(name_str, "null" | "true" | "false");
                                    root_acc.ensure_field(
                                        label,
                                        if binds {
                                            BindsInScope::Yes
                                        } else {
                                            BindsInScope::No
                                        },
                                        ident.span,
                                    );
                                    if binds {
                                        let name_hir = hir.intern_str(name_str);
                                        self.resolver
                                            .declare_package_field(name_hir, label, ident.span);
                                    }
                                }
                            }
                            ast::FieldLabelKind::String(str_lit) => {
                                let label_str = decode_string_lit(&str_lit, pf.ast, diags);
                                let label = hir.interner_mut().intern_label(
                                    &label_str,
                                    LabelKind::Regular,
                                    None,
                                );
                                root_acc.ensure_field(label, BindsInScope::No, str_lit.span);
                            }
                            ast::FieldLabelKind::Interpolation(_)
                            | ast::FieldLabelKind::Dynamic(_)
                            | ast::FieldLabelKind::Pattern(_) => {}
                        }
                    }
                }
            }
        }

        // Pass 2: Compile each file with its own file-block scope (imports, top-level lets/aliases).
        let mut module_ids = Vec::with_capacity(files.len());
        let mut pkg_attrs: SmallVec<[HirAttrId; 4]> = SmallVec::new();
        let mut pkg_attr_raw_seen: FxHashSet<StrId> = FxHashSet::default();
        let mut per_module_decls: FxHashMap<HirModuleId, Vec<HirDeclId>> = FxHashMap::default();

        for pf in files {
            let file_pkg_name = pf
                .file
                .package
                .as_ref()
                .map(|p| hir.intern_str(pf.ast.str(p.name.name)));

            let mod_id = hir.alloc_module(HirModule {
                file_id: pf.file.file_id,
                pkg_id,
                package_name: file_pkg_name,
                attrs: IdxRange::empty(),
                imports: IdxRange::empty(),
                decls: IdxRange::empty(),
                span: pf.file.span,
            });
            module_ids.push(mod_id);
            per_module_decls.insert(mod_id, Vec::new());

            self.resolver.begin_file(pf.file.file_id);

            // 2a. File-level preamble attributes (`AttrTarget::Package`).
            let mut mod_attrs: SmallVec<[HirAttrId; 4]> = SmallVec::new();
            for &attr_id in pf.ast.attr_list(pf.file.attrs) {
                let hir_aid = lower_attr(LowerAttrArgs {
                    attr_id,
                    target: AttrTarget::Package,
                    ast: pf.ast,
                    hir,
                });
                mod_attrs.push(hir_aid);
                let raw = hir.attr(hir_aid).raw;
                if pkg_attr_raw_seen.insert(raw) {
                    pkg_attrs.push(hir_aid);
                }
            }

            // 2b. File-scoped imports.
            let mut import_refs: SmallVec<[ImportRef; 8]> = SmallVec::new();
            let mut pending_import_decls: SmallVec<[(StrId, Span); 8]> = SmallVec::new();
            for &imp_decl_id in pf.ast.import_decls(pf.file.imports) {
                let imp_decl = pf.ast.import_decl(imp_decl_id);
                for &spec_id in pf.ast.import_specs(imp_decl.specs) {
                    let spec = pf.ast.import_spec(spec_id);
                    let path_str = pf.ast.str(spec.path);
                    let qual_str = spec.pkg_qualifier.map(|q| pf.ast.str(q));
                    let alias_str_opt = spec.alias.map(|a| pf.ast.str(a.name));

                    let resolved_ident = if let Some(alias_s) = alias_str_opt {
                        Some(alias_s)
                    } else if let Some(qual_s) = qual_str {
                        Some(qual_s)
                    } else {
                        infer_import_pkg_name(path_str)
                    };

                    let ident_str = if let Some(s) = resolved_ident {
                        s
                    } else {
                        emit_error(EmitErrorArgs {
                            diags,
                            code: E_INVALID_IMPORT,
                            span: spec.span,
                            message: format!(
                                "cannot determine package identifier for import '{path_str}'"
                            ),
                        });
                        ""
                    };

                    let alias_or_pkg_name = hir.intern_str(ident_str);
                    let import_path = hir.intern_str(path_str);
                    let pkg_qualifier = qual_str.map(|q| hir.intern_str(q));
                    let raw_path = hir.intern_str(pf.ast.str(spec.raw_path));

                    import_refs.push(ImportRef {
                        file_id: pf.file.file_id,
                        alias_or_pkg_name,
                        import_path,
                        pkg_qualifier,
                        raw_path,
                        span: spec.span,
                    });
                    pending_import_decls.push((alias_or_pkg_name, spec.span));
                }
            }
            let imports_range = hir.alloc_imports(import_refs);
            for (idx, (ident_id, span)) in pending_import_decls.into_iter().enumerate() {
                if !hir.str(ident_id).is_empty() {
                    let imp_raw_id =
                        u32::try_from(imports_range.start.index() + idx).unwrap_or(u32::MAX);
                    self.resolver
                        .declare_import(ScopeResolverDeclareImportArgs {
                            name: ident_id,
                            import_id: imp_raw_id,
                            span,
                            interner: hir.interner(),
                            diags,
                        });
                }
            }

            // 2c. Pre-register this file's top-level field names, file-scoped lets, and file-scoped aliases.
            let file_decls = pf.ast.decl_list(pf.file.decls);
            for &decl_id in file_decls {
                if let ast::Decl::Field(fid) = pf.ast.decl(decl_id) {
                    let field = pf.ast.field(*fid);
                    if let Some(first) = pf.ast.field_labels(field.labels).first()
                        && let ast::FieldLabelKind::Ident(ident) = first.kind
                    {
                        let name_str = pf.ast.str(ident.name);
                        if name_str != "_" && !matches!(name_str, "null" | "true" | "false") {
                            let name_hir = hir.intern_str(name_str);
                            self.resolver
                                .mark_file_field(ScopeResolverMarkFileFieldArgs {
                                    name: name_hir,
                                    span: ident.span,
                                    interner: hir.interner(),
                                    diags,
                                });
                        }
                    }
                }
            }
            let slots =
                self.preregister_lets_and_aliases(CueCompilerPreregisterLetsAndAliasesArgs {
                    decls: file_decls,
                    ast: pf.ast,
                    hir,
                    diags,
                });

            // 2d. Lower all top-level declarations in this file into `root_acc`.
            let ctx = LowerCtx {
                ast: pf.ast,
                pkg_id,
                module_id: Some(mod_id),
                in_pattern_label: false,
            };
            for &decl_id in file_decls {
                self.lower_decl_into(CueCompilerLowerDeclIntoArgs {
                    decl_id,
                    slots: &slots,
                    ctx: &ctx,
                    acc: &mut root_acc,
                    hir,
                    diags,
                });
            }

            let mod_attrs_range = hir.alloc_attr_list(mod_attrs);
            let module_mut = hir.module_mut(mod_id);
            module_mut.attrs = mod_attrs_range;
            module_mut.imports = imports_range;

            self.resolver.end_file();
        }

        let root_struct = root_acc.finalize(pkg_span, hir, Some(&mut per_module_decls));
        for &mod_id in &module_ids {
            if let Some(decls_vec) = per_module_decls.remove(&mod_id) {
                let range = hir.alloc_decl_list(decls_vec);
                hir.module_mut(mod_id).decls = range;
            }
        }

        let modules = hir.alloc_module_list(module_ids);
        let attrs = hir.alloc_attr_list(pkg_attrs);
        hir.alloc_package(HirPackage {
            pkg_id,
            package_name,
            modules,
            attrs,
            root_struct,
            span: pkg_span,
        })
    }

    fn compile_expr<D: DiagnosticSink>(
        &mut self,
        CompilerCompileExprArgs {
            expr,
            ast,
            pkg_id,
            hir,
            diags,
        }: CompilerCompileExprArgs<'_, '_, '_, D>,
    ) -> HirExprId {
        self.resolver.begin_package(pkg_id);
        let ctx = LowerCtx {
            ast,
            pkg_id,
            module_id: None,
            in_pattern_label: false,
        };
        self.lower_expr(CueCompilerLowerExprArgs {
            expr_id: expr,
            ctx: &ctx,
            hir,
            diags,
        })
    }
}

struct CueCompilerPreregisterLetsAndAliasesArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    decls: &'a0 [ast::DeclId],
    ast: &'a1 AstArena,
    hir: &'a2 mut HirArena,
    diags: &'a3 mut D,
}

struct CueCompilerRegisterSingleLabelAliasesArgs<'a0, 'a1, 'a2, D: DiagnosticSink> {
    label: ast::FieldLabel,
    ast: &'a0 AstArena,
    hir: &'a1 mut HirArena,
    diags: &'a2 mut D,
}

struct CueCompilerLowerStructArgs<'a0, 'a1, 'a2, 'a3, 'a4, D: DiagnosticSink> {
    st: &'a0 ast::StructLit,
    ctx: &'a1 LowerCtx<'a2>,
    hir: &'a3 mut HirArena,
    diags: &'a4 mut D,
}

struct CueCompilerLowerDeclIntoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, D: DiagnosticSink> {
    decl_id: ast::DeclId,
    slots: &'a0 PredeclaredScopeSlots,
    ctx: &'a1 LowerCtx<'a2>,
    acc: &'a3 mut StructAccumulator,
    hir: &'a4 mut HirArena,
    diags: &'a5 mut D,
}

struct CueCompilerLowerFieldHeadArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, D: DiagnosticSink> {
    head: FieldHead<'a0>,
    ctx: &'a1 LowerCtx<'a2>,
    acc: &'a3 mut StructAccumulator,
    hir: &'a4 mut HirArena,
    diags: &'a5 mut D,
}

struct CueCompilerLowerStaticFieldArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, D: DiagnosticSink> {
    head: FieldHead<'a0>,
    label: LabelId,
    slot: usize,
    ctx: &'a1 LowerCtx<'a2>,
    acc: &'a3 mut StructAccumulator,
    hir: &'a4 mut HirArena,
    diags: &'a5 mut D,
}

struct CueCompilerLowerDynamicFieldArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, D: DiagnosticSink> {
    head: FieldHead<'a0>,
    ctx: &'a1 LowerCtx<'a2>,
    acc: &'a3 mut StructAccumulator,
    hir: &'a4 mut HirArena,
    diags: &'a5 mut D,
}

struct CueCompilerLowerShorthandOrLeafArgs<'a0, 'a1, 'a2, 'a3, 'a4, D: DiagnosticSink> {
    rest: &'a0 [ast::FieldLabel],
    leaf_value: ast::ExprId,
    leaf_attrs: IdxRange<ast::AttrItemId>,
    ctx: &'a1 LowerCtx<'a2>,
    hir: &'a3 mut HirArena,
    diags: &'a4 mut D,
}

struct CueCompilerLowerFieldValueArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    expr_id: ast::ExprId,
    ctx: &'a0 LowerCtx<'a1>,
    hir: &'a2 mut HirArena,
    diags: &'a3 mut D,
}

struct CueCompilerLowerComprehensionArgs<'a0, 'a1, 'a2, 'a3, 'a4, D: DiagnosticSink> {
    comp: &'a0 ast::Comprehension,
    ctx: &'a1 LowerCtx<'a2>,
    hir: &'a3 mut HirArena,
    diags: &'a4 mut D,
}

struct CueCompilerLowerInterpArgs<'a0, 'a1, 'a2, 'a3, 'a4, D: DiagnosticSink> {
    interp: &'a0 ast::InterpLit,
    ctx: &'a1 LowerCtx<'a2>,
    hir: &'a3 mut HirArena,
    diags: &'a4 mut D,
}

struct CueCompilerLowerExprArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    expr_id: ast::ExprId,
    ctx: &'a0 LowerCtx<'a1>,
    hir: &'a2 mut HirArena,
    diags: &'a3 mut D,
}

struct CueCompilerCollectDisjunctionArmsArgs<'a0, 'a1, 'a2, 'a3, 'a4, D: DiagnosticSink> {
    expr_id: ast::ExprId,
    is_default: bool,
    allow_paren_for_default: bool,
    ctx: &'a0 LowerCtx<'a1>,
    hir: &'a2 mut HirArena,
    diags: &'a3 mut D,
    arms: &'a4 mut SmallVec<[HirDisjunctionArm; 4]>,
}

impl<R: ScopeResolver> CueCompiler<R> {
    /// Pre-registers `Decl::Let` and top-level label aliases (`prefix_alias`, `postfix_alias`,
    /// `Dynamic(Expr::Alias)`) for non-pattern fields in the current scope.
    fn preregister_lets_and_aliases<D: DiagnosticSink>(
        &mut self,
        CueCompilerPreregisterLetsAndAliasesArgs {
            decls,
            ast,
            hir,
            diags,
        }: CueCompilerPreregisterLetsAndAliasesArgs<'_, '_, '_, '_, D>,
    ) -> PredeclaredScopeSlots {
        let mut slots = PredeclaredScopeSlots::new();

        for &decl_id in decls {
            match ast.decl(decl_id) {
                ast::Decl::Let(let_decl) => {
                    let name_str = ast.str(let_decl.name.name);
                    let name_hir = hir.intern_str(name_str);
                    if let Some(slot) = self.resolver.declare_let(ScopeResolverDeclareLetArgs {
                        name: name_hir,
                        span: let_decl.name.span,
                        interner: hir.interner(),
                        diags,
                    }) {
                        let label = hir
                            .interner_mut()
                            .intern_label(name_str, LabelKind::Let, None);
                        slots.lets.insert(
                            decl_id,
                            HirBinding {
                                label,
                                slot,
                                span: let_decl.name.span,
                            },
                        );
                    }
                }
                ast::Decl::Field(fid) => {
                    let field = ast.field(*fid);
                    if let Some(&first) = ast.field_labels(field.labels).first() {
                        if matches!(first.kind, ast::FieldLabelKind::Pattern(_)) {
                            // Pattern aliases live inside the pattern field's own inner scope.
                            continue;
                        }
                        let aliases = self.register_single_label_aliases(
                            CueCompilerRegisterSingleLabelAliasesArgs {
                                label: first,
                                ast,
                                hir,
                                diags,
                            },
                        );
                        if aliases.prefix_or_label.is_some() || aliases.value.is_some() {
                            slots.field_aliases.insert(decl_id, aliases);
                        }
                    }
                }
                _ => {}
            }
        }

        slots
    }

    fn register_single_label_aliases<D: DiagnosticSink>(
        &mut self,
        CueCompilerRegisterSingleLabelAliasesArgs {
            label,
            ast,
            hir,
            diags,
        }: CueCompilerRegisterSingleLabelAliasesArgs<'_, '_, '_, D>,
    ) -> PredeclaredFieldAliases {
        let mut out = PredeclaredFieldAliases::default();

        // 1. Legacy prefix alias: `X=label`
        if let Some(prefix) = label.prefix_alias {
            let name_str = ast.str(prefix.name);
            let name_hir = hir.intern_str(name_str);
            if let Some(slot) =
                self.resolver
                    .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                        name: name_hir,
                        is_alias: true,
                        span: prefix.span,
                        interner: hir.interner(),
                        diags,
                    })
            {
                let lbl_id = hir
                    .interner_mut()
                    .intern_label(name_str, LabelKind::Alias, None);
                out.value = Some(HirBinding {
                    label: lbl_id,
                    slot,
                    span: prefix.span,
                });
            }
        }

        // 2. Dynamic label inner alias if manually constructed: `(X=expr)`
        if let ast::FieldLabelKind::Dynamic(dyn_expr) = label.kind
            && let ast::Expr::Alias { name, .. } = ast.expr(dyn_expr)
        {
            let name_str = ast.str(name.name);
            let name_hir = hir.intern_str(name_str);
            if let Some(slot) =
                self.resolver
                    .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                        name: name_hir,
                        is_alias: true,
                        span: name.span,
                        interner: hir.interner(),
                        diags,
                    })
            {
                let lbl_id = hir
                    .interner_mut()
                    .intern_label(name_str, LabelKind::Alias, None);
                if out.value.is_some() {
                    emit_error(EmitErrorArgs {
                        diags,
                        code: E_DUPLICATE_BINDING,
                        span: name.span,
                        message: format!("multiple value aliases on dynamic label ('{name_str}')"),
                    });
                } else {
                    out.value = Some(HirBinding {
                        label: lbl_id,
                        slot,
                        span: name.span,
                    });
                }
            }
        }

        // 3. CUE v0.18+ postfix alias: `~X` / `~(X)` / `~(K, V)`
        if let Some(pa) = label.postfix_alias {
            if let Some(k_ident) = pa.label_alias {
                let k_str = ast.str(k_ident.name);
                let k_hir = hir.intern_str(k_str);
                if let Some(slot) = self.resolver.declare_binder_allow_blank(
                    ScopeResolverDeclareBinderAllowBlankArgs {
                        name: k_hir,
                        is_alias: true,
                        span: k_ident.span,
                        interner: hir.interner(),
                        diags,
                    },
                ) {
                    let lbl_id = hir
                        .interner_mut()
                        .intern_label(k_str, LabelKind::Alias, None);
                    out.prefix_or_label = Some(HirBinding {
                        label: lbl_id,
                        slot,
                        span: k_ident.span,
                    });
                }
            }
            let v_str = ast.str(pa.value_alias.name);
            let v_hir = hir.intern_str(v_str);
            if let Some(slot) =
                self.resolver
                    .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                        name: v_hir,
                        is_alias: true,
                        span: pa.value_alias.span,
                        interner: hir.interner(),
                        diags,
                    })
            {
                let lbl_id = hir
                    .interner_mut()
                    .intern_label(v_str, LabelKind::Alias, None);
                if out.value.is_some() {
                    emit_error(EmitErrorArgs {
                        diags,
                        code: E_DUPLICATE_BINDING,
                        span: pa.value_alias.span,
                        message: format!("duplicate value alias '{v_str}' on field label"),
                    });
                } else {
                    out.value = Some(HirBinding {
                        label: lbl_id,
                        slot,
                        span: pa.value_alias.span,
                    });
                }
            }
        }

        out
    }

    fn lower_struct<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerStructArgs {
            st,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerStructArgs<'_, '_, '_, '_, '_, D>,
    ) -> HirStructId {
        self.resolver.push_scope(ScopeKind::Struct);

        let mut acc = StructAccumulator::new(if st.closed_hash {
            ClosedHash::Yes
        } else {
            ClosedHash::No
        });
        let decl_ids = ctx.ast.decl_list(st.decls);

        // Pass 1a: Register concrete field labels in this struct scope.
        for &decl_id in decl_ids {
            if let ast::Decl::Field(fid) = ctx.ast.decl(decl_id) {
                let field = ctx.ast.field(*fid);
                if let Some(&first) = ctx.ast.field_labels(field.labels).first() {
                    match first.kind {
                        ast::FieldLabelKind::Ident(ident) => {
                            let name_str = ctx.ast.str(ident.name);
                            let label =
                                intern_field_ident_label(name_str, ctx.pkg_id, hir.interner_mut());
                            if name_str == "_" {
                                emit_error(EmitErrorArgs {
                                    diags,
                                    code: E_INVALID_BINDING,
                                    span: ident.span,
                                    message: "cannot use '_' as label",
                                });
                            } else {
                                let binds = !matches!(name_str, "null" | "true" | "false");
                                if binds {
                                    let name_hir = hir.intern_str(name_str);
                                    self.resolver.declare_field(ScopeResolverDeclareFieldArgs {
                                        name: name_hir,
                                        label,
                                        span: ident.span,
                                        interner: hir.interner(),
                                        diags,
                                    });
                                }
                                acc.ensure_field(
                                    label,
                                    if binds {
                                        BindsInScope::Yes
                                    } else {
                                        BindsInScope::No
                                    },
                                    ident.span,
                                );
                            }
                        }
                        ast::FieldLabelKind::String(str_lit) => {
                            let label_str = decode_string_lit(&str_lit, ctx.ast, diags);
                            let label = hir.interner_mut().intern_label(
                                &label_str,
                                LabelKind::Regular,
                                None,
                            );
                            acc.ensure_field(label, BindsInScope::No, str_lit.span);
                        }
                        ast::FieldLabelKind::Interpolation(_)
                        | ast::FieldLabelKind::Dynamic(_)
                        | ast::FieldLabelKind::Pattern(_) => {}
                    }
                }
            }
        }

        // Pass 1b: Register `let`s and non-pattern field aliases in this struct scope.
        let slots = self.preregister_lets_and_aliases(CueCompilerPreregisterLetsAndAliasesArgs {
            decls: decl_ids,
            ast: ctx.ast,
            hir,
            diags,
        });

        // Pass 2: Lower all declarations in source order.
        let inner_ctx = LowerCtx {
            in_pattern_label: false,
            ..*ctx
        };
        for &decl_id in decl_ids {
            self.lower_decl_into(CueCompilerLowerDeclIntoArgs {
                decl_id,
                slots: &slots,
                ctx: &inner_ctx,
                acc: &mut acc,
                hir,
                diags,
            });
        }

        let struct_id = acc.finalize(st.span, hir, None);
        self.resolver.pop_scope();
        struct_id
    }

    fn lower_decl_into<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerDeclIntoArgs {
            decl_id,
            slots,
            ctx,
            acc,
            hir,
            diags,
        }: CueCompilerLowerDeclIntoArgs<'_, '_, '_, '_, '_, '_, D>,
    ) {
        match ctx.ast.decl(decl_id) {
            ast::Decl::Field(fid) => {
                let field = ctx.ast.field(*fid);
                let labels = ctx.ast.field_labels(field.labels);
                if labels.is_empty() {
                    acc.decls.push(PendingDecl::Bad {
                        span: field.span,
                        module: ctx.module_id,
                    });
                    return;
                }
                let first = labels[0];
                let rest = &labels[1..];
                let field_aliases = slots
                    .field_aliases
                    .get(&decl_id)
                    .copied()
                    .unwrap_or_default();
                let mut field_attrs: SmallVec<[HirAttrId; 4]> = SmallVec::new();
                if rest.is_empty() {
                    for &aid in ctx.ast.attr_list(field.attrs) {
                        field_attrs.push(lower_attr(LowerAttrArgs {
                            attr_id: aid,
                            target: AttrTarget::Field,
                            ast: ctx.ast,
                            hir,
                        }));
                    }
                }
                let attrs_range = hir.alloc_attr_list(field_attrs.iter().copied());

                self.lower_field_head(CueCompilerLowerFieldHeadArgs {
                    head: FieldHead {
                        first,
                        rest,
                        leaf_value: field.value,
                        leaf_attrs: field.attrs,
                        head_attrs_range: attrs_range,
                        head_attrs_slice: &field_attrs,
                        full_span: field.span,
                        field_aliases,
                    },
                    ctx,
                    acc,
                    hir,
                    diags,
                });
            }
            ast::Decl::Let(let_decl) => {
                let name_str = ctx.ast.str(let_decl.name.name);
                let name_hir = hir.intern_str(name_str);
                let had_binding = slots.lets.get(&decl_id).copied();
                if had_binding.is_some() {
                    self.resolver.set_hidden_in_current(Some(name_hir), None);
                }
                let value = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: let_decl.value,
                    ctx,
                    hir,
                    diags,
                });
                if had_binding.is_some() {
                    self.resolver.set_hidden_in_current(None, None);
                }
                if let Some(binding) = had_binding {
                    let let_id = hir.alloc_let(HirLet {
                        binding,
                        value,
                        module: ctx.module_id,
                        span: let_decl.span,
                    });
                    acc.lets.push(let_id);
                    acc.decls.push(PendingDecl::Let {
                        id: let_id,
                        module: ctx.module_id,
                    });
                }
            }
            ast::Decl::Ellipsis(ell) => {
                let ty = ell.ty.map(|e| {
                    self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: e,
                        ctx,
                        hir,
                        diags,
                    })
                });
                let ell_id = hir.alloc_ellipsis(HirEllipsis { ty, span: ell.span });
                acc.has_ellipsis = true;
                acc.ellipses.push(ell_id);
                acc.decls.push(PendingDecl::Ellipsis {
                    id: ell_id,
                    module: ctx.module_id,
                });
            }
            ast::Decl::Embedding(emb) => match &emb.kind {
                ast::EmbeddingKind::Expr(e) => {
                    let expr_id = self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: *e,
                        ctx,
                        hir,
                        diags,
                    });
                    acc.embeddings.push(expr_id);
                    acc.decls.push(PendingDecl::Embedding {
                        id: expr_id,
                        module: ctx.module_id,
                    });
                }
                ast::EmbeddingKind::Comprehension(comp) => {
                    let comp_id = self.lower_comprehension(CueCompilerLowerComprehensionArgs {
                        comp,
                        ctx,
                        hir,
                        diags,
                    });
                    acc.comprehensions.push(comp_id);
                    acc.decls.push(PendingDecl::Comprehension {
                        id: comp_id,
                        module: ctx.module_id,
                    });
                }
            },
            ast::Decl::Attr(attr_id) => {
                let hir_aid = lower_attr(LowerAttrArgs {
                    attr_id: *attr_id,
                    target: AttrTarget::Struct,
                    ast: ctx.ast,
                    hir,
                });
                acc.push_struct_attr(hir_aid, hir);
                acc.decls.push(PendingDecl::Attr {
                    id: hir_aid,
                    module: ctx.module_id,
                });
            }
            ast::Decl::Bad(span) => {
                acc.decls.push(PendingDecl::Bad {
                    span: *span,
                    module: ctx.module_id,
                });
            }
        }
    }

    fn lower_field_head<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerFieldHeadArgs {
            head,
            ctx,
            acc,
            hir,
            diags,
        }: CueCompilerLowerFieldHeadArgs<'_, '_, '_, '_, '_, '_, D>,
    ) {
        let (label, binds_in_scope, label_span) = match head.first.kind {
            ast::FieldLabelKind::Ident(ident) => {
                let name = ctx.ast.str(ident.name);
                if name == "_" {
                    self.lower_shorthand_or_leaf(CueCompilerLowerShorthandOrLeafArgs {
                        rest: head.rest,
                        leaf_value: head.leaf_value,
                        leaf_attrs: head.leaf_attrs,
                        ctx,
                        hir,
                        diags,
                    });
                    acc.decls.push(PendingDecl::Bad {
                        span: head.full_span,
                        module: ctx.module_id,
                    });
                    return;
                }
                let label = intern_field_ident_label(name, ctx.pkg_id, hir.interner_mut());
                (label, true, ident.span)
            }
            ast::FieldLabelKind::String(str_lit) => {
                let name = decode_string_lit(&str_lit, ctx.ast, diags);
                let label = hir
                    .interner_mut()
                    .intern_label(&name, LabelKind::Regular, None);
                (label, false, str_lit.span)
            }
            ast::FieldLabelKind::Interpolation(_) | ast::FieldLabelKind::Dynamic(_) => {
                self.lower_dynamic_field(CueCompilerLowerDynamicFieldArgs {
                    head,
                    ctx,
                    acc,
                    hir,
                    diags,
                });
                return;
            }
            ast::FieldLabelKind::Pattern(pat_expr) => {
                let FieldHead {
                    first,
                    rest,
                    leaf_value,
                    leaf_attrs,
                    head_attrs_range,
                    full_span,
                    ..
                } = head;
                let (inner_pat, inner_key_alias) = match ctx.ast.expr(pat_expr) {
                    ast::Expr::Alias { name, value, .. } => (*value, Some(*name)),
                    _ => (pat_expr, None),
                };

                // Lower the pattern expression in enclosing scope, guarding against same-struct refs.
                let pat_ctx = LowerCtx {
                    in_pattern_label: self.config.check_pattern_self_refs,
                    ..*ctx
                };
                let pattern = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: inner_pat,
                    ctx: &pat_ctx,
                    hir,
                    diags,
                });

                // Collect pattern inner aliases: key_alias (slot) and value_alias (slot).
                let has_any_alias = inner_key_alias.is_some()
                    || first.prefix_alias.is_some()
                    || first.postfix_alias.is_some();

                let mut key_alias: Option<HirBinding> = None;
                let mut value_alias: Option<HirBinding> = None;

                if has_any_alias {
                    self.resolver.push_scope(ScopeKind::Pattern);

                    if let Some(ident) = first.prefix_alias {
                        let s = ctx.ast.str(ident.name);
                        let sid = hir.intern_str(s);
                        if let Some(slot) = self.resolver.declare_binder_allow_blank(
                            ScopeResolverDeclareBinderAllowBlankArgs {
                                name: sid,
                                is_alias: true,
                                span: ident.span,
                                interner: hir.interner(),
                                diags,
                            },
                        ) {
                            let lbl = hir.interner_mut().intern_label(s, LabelKind::Alias, None);
                            key_alias = Some(HirBinding {
                                label: lbl,
                                slot,
                                span: ident.span,
                            });
                        }
                    }

                    if let Some(ident) = inner_key_alias {
                        let s = ctx.ast.str(ident.name);
                        let sid = hir.intern_str(s);
                        if let Some(slot) = self.resolver.declare_binder_allow_blank(
                            ScopeResolverDeclareBinderAllowBlankArgs {
                                name: sid,
                                is_alias: true,
                                span: ident.span,
                                interner: hir.interner(),
                                diags,
                            },
                        ) {
                            let lbl = hir.interner_mut().intern_label(s, LabelKind::Alias, None);
                            if key_alias.is_some() {
                                emit_error(EmitErrorArgs {
                                    diags,
                                    code: E_DUPLICATE_BINDING,
                                    span: ident.span,
                                    message: format!("duplicate key alias '{s}' on pattern label"),
                                });
                            } else {
                                key_alias = Some(HirBinding {
                                    label: lbl,
                                    slot,
                                    span: ident.span,
                                });
                            }
                        }
                    }

                    if let Some(pa) = first.postfix_alias {
                        if let Some(k_ident) = pa.label_alias {
                            let s = ctx.ast.str(k_ident.name);
                            let sid = hir.intern_str(s);
                            if let Some(slot) = self.resolver.declare_binder_allow_blank(
                                ScopeResolverDeclareBinderAllowBlankArgs {
                                    name: sid,
                                    is_alias: true,
                                    span: k_ident.span,
                                    interner: hir.interner(),
                                    diags,
                                },
                            ) {
                                let lbl =
                                    hir.interner_mut().intern_label(s, LabelKind::Alias, None);
                                if key_alias.is_some() {
                                    emit_error(EmitErrorArgs {
                                        diags,
                                        code: E_DUPLICATE_BINDING,
                                        span: k_ident.span,
                                        message: format!(
                                            "duplicate key alias '{s}' on pattern label"
                                        ),
                                    });
                                } else {
                                    key_alias = Some(HirBinding {
                                        label: lbl,
                                        slot,
                                        span: k_ident.span,
                                    });
                                }
                            }
                        }
                        let v_str = ctx.ast.str(pa.value_alias.name);
                        let v_sid = hir.intern_str(v_str);
                        if let Some(slot) = self.resolver.declare_binder_allow_blank(
                            ScopeResolverDeclareBinderAllowBlankArgs {
                                name: v_sid,
                                is_alias: true,
                                span: pa.value_alias.span,
                                interner: hir.interner(),
                                diags,
                            },
                        ) {
                            let lbl =
                                hir.interner_mut()
                                    .intern_label(v_str, LabelKind::Alias, None);
                            value_alias = Some(HirBinding {
                                label: lbl,
                                slot,
                                span: pa.value_alias.span,
                            });
                        }
                    }
                }

                let val = self.lower_shorthand_or_leaf(CueCompilerLowerShorthandOrLeafArgs {
                    rest,
                    leaf_value,
                    leaf_attrs,
                    ctx,
                    hir,
                    diags,
                });
                if has_any_alias {
                    self.resolver.pop_scope();
                }

                let pat_id = hir.alloc_pattern(HirPattern {
                    pattern,
                    value: val,
                    key_alias,
                    value_alias,
                    attrs: head_attrs_range,
                    module: ctx.module_id,
                    span: full_span,
                });
                acc.patterns.push(pat_id);
                acc.decls.push(PendingDecl::Pattern {
                    id: pat_id,
                    module: ctx.module_id,
                });
                return;
            }
        };
        let slot = acc.ensure_field(
            label,
            if binds_in_scope {
                BindsInScope::Yes
            } else {
                BindsInScope::No
            },
            label_span,
        );
        self.lower_static_field(CueCompilerLowerStaticFieldArgs {
            head,
            label,
            slot,
            ctx,
            acc,
            hir,
            diags,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_static_field<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerStaticFieldArgs {
            head,
            label,
            slot,
            ctx,
            acc,
            hir,
            diags,
        }: CueCompilerLowerStaticFieldArgs<'_, '_, '_, '_, '_, '_, D>,
    ) {
        for (binding, target) in [
            (
                head.field_aliases.prefix_or_label,
                HirAliasTarget::FieldLabel { label },
            ),
            (
                head.field_aliases.value,
                HirAliasTarget::FieldValue { label },
            ),
        ] {
            if let Some(binding) = binding {
                acc.aliases.push(hir.alloc_alias(HirAlias {
                    binding,
                    target,
                    module: ctx.module_id,
                    span: binding.span,
                }));
            }
        }

        let span = head.first.span.merge(ctx.ast.expr(head.leaf_value).span());
        let value = self.lower_shorthand_or_leaf(CueCompilerLowerShorthandOrLeafArgs {
            rest: head.rest,
            leaf_value: head.leaf_value,
            leaf_attrs: head.leaf_attrs,
            ctx,
            hir,
            diags,
        });
        acc.push_conjunct(StructAccumulatorPushConjunctArgs {
            field_slot: slot,
            conjunct: HirFieldConjunct {
                value,
                constraint: head.first.constraint,
                attrs: head.head_attrs_range,
                module: ctx.module_id,
                span,
            },
            attr_ids: head.head_attrs_slice,
            module: ctx.module_id,
            hir,
        });
    }

    fn lower_dynamic_field<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerDynamicFieldArgs {
            head,
            ctx,
            acc,
            hir,
            diags,
        }: CueCompilerLowerDynamicFieldArgs<'_, '_, '_, '_, '_, '_, D>,
    ) {
        let key_alias = head.field_aliases.prefix_or_label;
        let value_alias = head.field_aliases.value;
        let hidden_key = key_alias.map(|b| hir.interner().label_str_id(b.label));
        let hidden_value = value_alias.map(|b| hir.interner().label_str_id(b.label));

        // A dynamic key cannot reference the aliases declared by its field.
        let has_aliases = hidden_key.is_some() || hidden_value.is_some();
        if has_aliases {
            self.resolver
                .set_hidden_in_current(hidden_key, hidden_value);
        }
        let key = match head.first.kind {
            ast::FieldLabelKind::Interpolation(interp) => {
                self.lower_interp(CueCompilerLowerInterpArgs {
                    interp: &interp,
                    ctx,
                    hir,
                    diags,
                })
            }
            ast::FieldLabelKind::Dynamic(expr) => {
                let inner = match ctx.ast.expr(expr) {
                    ast::Expr::Alias { value, .. } => *value,
                    _ => expr,
                };
                self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: inner,
                    ctx,
                    hir,
                    diags,
                })
            }
            _ => unreachable!("dynamic field requires an expression or interpolation"),
        };
        if has_aliases {
            self.resolver.set_hidden_in_current(None, None);
        }

        let value = self.lower_shorthand_or_leaf(CueCompilerLowerShorthandOrLeafArgs {
            rest: head.rest,
            leaf_value: head.leaf_value,
            leaf_attrs: head.leaf_attrs,
            ctx,
            hir,
            diags,
        });
        let dyn_field = hir.alloc_dynamic_field(HirDynamicField {
            key,
            value,
            constraint: head.first.constraint,
            key_alias,
            value_alias,
            attrs: head.head_attrs_range,
            module: ctx.module_id,
            span: head.full_span,
        });
        for (binding, target) in [
            (key_alias, HirAliasTarget::DynamicLabel { dyn_field }),
            (value_alias, HirAliasTarget::DynamicValue { dyn_field }),
        ] {
            if let Some(binding) = binding {
                acc.aliases.push(hir.alloc_alias(HirAlias {
                    binding,
                    target,
                    module: ctx.module_id,
                    span: binding.span,
                }));
            }
        }
        acc.dynamic_fields.push(dyn_field);
        acc.decls.push(PendingDecl::DynamicField {
            id: dyn_field,
            module: ctx.module_id,
        });
    }

    fn lower_shorthand_or_leaf<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerShorthandOrLeafArgs {
            rest,
            leaf_value,
            leaf_attrs,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerShorthandOrLeafArgs<'_, '_, '_, '_, '_, D>,
    ) -> HirExprId {
        if rest.is_empty() {
            return self.lower_field_value(CueCompilerLowerFieldValueArgs {
                expr_id: leaf_value,
                ctx,
                hir,
                diags,
            });
        }

        let first = rest[0];
        let tail = &rest[1..];
        let val_span = ctx.ast.expr(leaf_value).span();
        let chain_span = first.span.merge(val_span);

        self.resolver.push_scope(ScopeKind::Struct);
        let mut acc = StructAccumulator::new(ClosedHash::No);

        if let ast::FieldLabelKind::Ident(ident) = first.kind {
            let name_str = ctx.ast.str(ident.name);
            if name_str == "_" {
                emit_error(EmitErrorArgs {
                    diags,
                    code: E_INVALID_BINDING,
                    span: ident.span,
                    message: "cannot use '_' as label",
                });
            } else {
                let label = intern_field_ident_label(name_str, ctx.pkg_id, hir.interner_mut());
                let binds = !matches!(name_str, "null" | "true" | "false");
                if binds {
                    let name_hir = hir.intern_str(name_str);
                    self.resolver.declare_field(ScopeResolverDeclareFieldArgs {
                        name: name_hir,
                        label,
                        span: ident.span,
                        interner: hir.interner(),
                        diags,
                    });
                }
                acc.ensure_field(
                    label,
                    if binds {
                        BindsInScope::Yes
                    } else {
                        BindsInScope::No
                    },
                    ident.span,
                );
            }
        } else if let ast::FieldLabelKind::String(str_lit) = first.kind {
            let label_str = decode_string_lit(&str_lit, ctx.ast, diags);
            let label = hir
                .interner_mut()
                .intern_label(&label_str, LabelKind::Regular, None);
            acc.ensure_field(label, BindsInScope::No, str_lit.span);
        }

        let aliases = if matches!(first.kind, ast::FieldLabelKind::Pattern(_)) {
            PredeclaredFieldAliases::default()
        } else {
            self.register_single_label_aliases(CueCompilerRegisterSingleLabelAliasesArgs {
                label: first,
                ast: ctx.ast,
                hir,
                diags,
            })
        };

        let mut leaf_attr_ids: SmallVec<[HirAttrId; 4]> = SmallVec::new();
        if tail.is_empty() {
            for &aid in ctx.ast.attr_list(leaf_attrs) {
                leaf_attr_ids.push(lower_attr(LowerAttrArgs {
                    attr_id: aid,
                    target: AttrTarget::Field,
                    ast: ctx.ast,
                    hir,
                }));
            }
        }
        let attrs_range = hir.alloc_attr_list(leaf_attr_ids.iter().copied());

        self.lower_field_head(CueCompilerLowerFieldHeadArgs {
            head: FieldHead {
                first,
                rest: tail,
                leaf_value,
                leaf_attrs,
                head_attrs_range: attrs_range,
                head_attrs_slice: &leaf_attr_ids,
                full_span: chain_span,
                field_aliases: aliases,
            },
            ctx,
            acc: &mut acc,
            hir,
            diags,
        });

        let struct_id = acc.finalize(chain_span, hir, None);
        self.resolver.pop_scope();
        hir.alloc_expr(HirExpr::Struct {
            struct_id,
            span: chain_span,
        })
    }

    fn lower_field_value<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerFieldValueArgs {
            expr_id,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerFieldValueArgs<'_, '_, '_, '_, D>,
    ) -> HirExprId {
        if let ast::Expr::Alias {
            name, value, span, ..
        } = ctx.ast.expr(expr_id)
        {
            let name_str = ctx.ast.str(name.name);
            let name_hir = hir.intern_str(name_str);
            self.resolver.push_scope(ScopeKind::ValueAlias);
            let slot = self
                .resolver
                .declare_alias(ScopeResolverDeclareAliasArgs {
                    name: name_hir,
                    span: name.span,
                    interner: hir.interner(),
                    diags,
                })
                .unwrap_or(0);
            let inner = self.lower_expr(CueCompilerLowerExprArgs {
                expr_id: *value,
                ctx,
                hir,
                diags,
            });
            self.resolver.pop_scope();

            let lbl = hir
                .interner_mut()
                .intern_label(name_str, LabelKind::Alias, None);
            return hir.alloc_expr(HirExpr::ValueAlias {
                alias: HirBinding {
                    label: lbl,
                    slot,
                    span: name.span,
                },
                expr: inner,
                span: *span,
            });
        }
        self.lower_expr(CueCompilerLowerExprArgs {
            expr_id,
            ctx,
            hir,
            diags,
        })
    }

    fn lower_comprehension<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerComprehensionArgs {
            comp,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerComprehensionArgs<'_, '_, '_, '_, '_, D>,
    ) -> HirComprehensionId {
        let mut clauses_out: SmallVec<[HirClauseId; 4]> = SmallVec::new();
        let mut pushed_scopes = 0usize;

        for &stmt_id in ctx.ast.stmt_list(comp.clauses) {
            match ctx.ast.stmt(stmt_id) {
                ast::Stmt::For(c) => {
                    let source = self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: c.source,
                        ctx,
                        hir,
                        diags,
                    });
                    self.resolver.push_scope(ScopeKind::ComprehensionClause);
                    pushed_scopes += 1;

                    let key = c.key.map(|k_ident| {
                        let k_str = ctx.ast.str(k_ident.name);
                        let k_hir = hir.intern_str(k_str);
                        let slot = self
                            .resolver
                            .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                                name: k_hir,
                                is_alias: false,
                                span: k_ident.span,
                                interner: hir.interner(),
                                diags,
                            })
                            .unwrap_or(u32::MAX);
                        let lbl = hir.interner_mut().intern_label(k_str, LabelKind::Let, None);
                        HirBinding {
                            label: lbl,
                            slot,
                            span: k_ident.span,
                        }
                    });

                    let v_str = ctx.ast.str(c.value.name);
                    let v_hir = hir.intern_str(v_str);
                    let v_slot = self
                        .resolver
                        .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                            name: v_hir,
                            is_alias: false,
                            span: c.value.span,
                            interner: hir.interner(),
                            diags,
                        })
                        .unwrap_or(u32::MAX);
                    let v_lbl = hir.interner_mut().intern_label(v_str, LabelKind::Let, None);
                    let value = HirBinding {
                        label: v_lbl,
                        slot: v_slot,
                        span: c.value.span,
                    };

                    let cid = hir.alloc_clause(HirClause::For {
                        key,
                        value,
                        source,
                        span: c.span,
                    });
                    clauses_out.push(cid);
                }
                ast::Stmt::If(c) => {
                    let cond = self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: c.cond,
                        ctx,
                        hir,
                        diags,
                    });
                    let cid = hir.alloc_clause(HirClause::If { cond, span: c.span });
                    clauses_out.push(cid);
                }
                ast::Stmt::Let(c) => {
                    let val = self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: c.value,
                        ctx,
                        hir,
                        diags,
                    });
                    self.resolver.push_scope(ScopeKind::ComprehensionClause);
                    pushed_scopes += 1;

                    let n_str = ctx.ast.str(c.name.name);
                    let n_hir = hir.intern_str(n_str);
                    let slot = self
                        .resolver
                        .declare_let(ScopeResolverDeclareLetArgs {
                            name: n_hir,
                            span: c.name.span,
                            interner: hir.interner(),
                            diags,
                        })
                        .unwrap_or(u32::MAX);
                    let lbl = hir.interner_mut().intern_label(n_str, LabelKind::Let, None);
                    let cid = hir.alloc_clause(HirClause::Let {
                        binding: HirBinding {
                            label: lbl,
                            slot,
                            span: c.name.span,
                        },
                        value: val,
                        span: c.span,
                    });
                    clauses_out.push(cid);
                }
                ast::Stmt::Try(c) => {
                    if let Some((ident, expr)) = c.binding {
                        let val = self.lower_expr(CueCompilerLowerExprArgs {
                            expr_id: expr,
                            ctx,
                            hir,
                            diags,
                        });
                        self.resolver.push_scope(ScopeKind::ComprehensionClause);
                        pushed_scopes += 1;

                        let n_str = ctx.ast.str(ident.name);
                        let n_hir = hir.intern_str(n_str);
                        let slot = self
                            .resolver
                            .declare_binder_allow_blank(ScopeResolverDeclareBinderAllowBlankArgs {
                                name: n_hir,
                                is_alias: false,
                                span: ident.span,
                                interner: hir.interner(),
                                diags,
                            })
                            .unwrap_or(u32::MAX);
                        let lbl = hir.interner_mut().intern_label(n_str, LabelKind::Let, None);
                        let cid = hir.alloc_clause(HirClause::Try {
                            binding: Some(HirBinding {
                                label: lbl,
                                slot,
                                span: ident.span,
                            }),
                            value: Some(val),
                            span: c.span,
                        });
                        clauses_out.push(cid);
                    } else {
                        let cid = hir.alloc_clause(HirClause::Try {
                            binding: None,
                            value: None,
                            span: c.span,
                        });
                        clauses_out.push(cid);
                    }
                }
            }
        }

        let body_ctx = LowerCtx {
            in_pattern_label: false,
            ..*ctx
        };
        let body = self.lower_expr(CueCompilerLowerExprArgs {
            expr_id: comp.body,
            ctx: &body_ctx,
            hir,
            diags,
        });

        for _ in 0..pushed_scopes {
            self.resolver.pop_scope();
        }

        let fallback = comp.fallback.map(|fb| {
            let fb_body = self.lower_expr(CueCompilerLowerExprArgs {
                expr_id: fb.body,
                ctx: &body_ctx,
                hir,
                diags,
            });
            HirFallback {
                kind: fb.kind,
                body: fb_body,
                span: fb.span,
            }
        });

        let clauses_range = hir.alloc_clause_list(clauses_out);
        hir.alloc_comprehension(HirComprehension {
            clauses: clauses_range,
            body,
            fallback,
            span: comp.span,
        })
    }

    fn lower_interp<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerInterpArgs {
            interp,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerInterpArgs<'_, '_, '_, '_, '_, D>,
    ) -> HirExprId {
        let mut parts_out: SmallVec<[HirInterpPart; 8]> = SmallVec::new();
        for part in ctx.ast.interp_parts(interp.parts) {
            match *part {
                ast::InterpPart::Str { value, span, .. } => {
                    let s = ctx.ast.str(value);
                    let id = hir.intern_str(s);
                    parts_out.push(HirInterpPart::Str { value: id, span });
                }
                ast::InterpPart::Bytes { value, span, .. } => {
                    let b = ctx.ast.bytes(value);
                    let bspan = hir.alloc_bytes(b);
                    parts_out.push(HirInterpPart::Bytes { value: bspan, span });
                }
                ast::InterpPart::Expr { expr, span } => {
                    let expr_id = self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: expr,
                        ctx,
                        hir,
                        diags,
                    });
                    parts_out.push(HirInterpPart::Expr {
                        expr: expr_id,
                        span,
                    });
                }
            }
        }
        let range = hir.alloc_interp_parts(parts_out);
        hir.alloc_expr(HirExpr::Interpolate {
            is_bytes: interp.is_bytes,
            parts: range,
            span: interp.span,
        })
    }

    fn lower_expr<D: DiagnosticSink>(
        &mut self,
        CueCompilerLowerExprArgs {
            expr_id,
            ctx,
            hir,
            diags,
        }: CueCompilerLowerExprArgs<'_, '_, '_, '_, D>,
    ) -> HirExprId {
        match ctx.ast.expr(expr_id) {
            ast::Expr::Ident(ident) => {
                let name_str = ctx.ast.str(ident.name);
                let name_hir = hir.intern_str(name_str);

                if ctx.in_pattern_label && self.resolver.is_declared_in_current_struct(name_hir) {
                    emit_error(EmitErrorArgs {
                        diags,
                        code: E_PATTERN_SELF_REF,
                        span: ident.span,
                        message: format!(
                            "reference '{name_str}' in pattern label refers to field against which it would be matched"
                        ),
                    });
                    return hir.alloc_expr(HirExpr::Error(ident.span));
                }

                if let Some(resolved) = self.resolver.resolve_ident(name_str, name_hir) {
                    hir.alloc_expr(HirExpr::Ref {
                        reference: resolved,
                        span: ident.span,
                    })
                } else if name_str.starts_with("__") {
                    emit_error(EmitErrorArgs {
                        diags,
                        code: E_UNKNOWN_RESERVED_IDENT,
                        span: ident.span,
                        message: format!("unknown reserved universe identifier '{name_str}'"),
                    });
                    hir.alloc_expr(HirExpr::Error(ident.span))
                } else if self.config.permissive_unresolved {
                    hir.alloc_expr(HirExpr::Unresolved {
                        name: name_hir,
                        span: ident.span,
                    })
                } else {
                    emit_error(EmitErrorArgs {
                        diags,
                        code: E_UNBOUND_IDENT,
                        span: ident.span,
                        message: format!("reference '{name_str}' not found"),
                    });
                    hir.alloc_expr(HirExpr::Error(ident.span))
                }
            }
            ast::Expr::Bottom(span) => hir.alloc_expr(HirExpr::Bottom(*span)),
            ast::Expr::Null(span) => hir.alloc_expr(HirExpr::Null(*span)),
            ast::Expr::Bool { value, span } => hir.alloc_expr(HirExpr::Bool {
                value: *value,
                span: *span,
            }),
            ast::Expr::Int(lit) => lower_number(LowerNumberArgs {
                raw: ctx.ast.str(lit.raw),
                span: lit.span,
                kind: "integer",
                hir,
                diags,
            }),
            ast::Expr::Float(lit) => lower_number(LowerNumberArgs {
                raw: ctx.ast.str(lit.raw),
                span: lit.span,
                kind: "float",
                hir,
                diags,
            }),
            ast::Expr::String(lit) => {
                let decoded = decode_string_lit(lit, ctx.ast, diags);
                let value = hir.intern_str(&decoded);
                hir.alloc_expr(HirExpr::String {
                    value,
                    span: lit.span,
                })
            }
            ast::Expr::Bytes(lit) => {
                let bytes = decode_bytes_lit(lit, ctx.ast, diags);
                let value = hir.alloc_bytes(&bytes);
                hir.alloc_expr(HirExpr::Bytes {
                    value,
                    span: lit.span,
                })
            }
            ast::Expr::Interpolation(interp) => self.lower_interp(CueCompilerLowerInterpArgs {
                interp,
                ctx,
                hir,
                diags,
            }),
            ast::Expr::List(list) => {
                let mut elems: SmallVec<[HirExprId; 8]> = SmallVec::new();
                for &elem_id in ctx.ast.expr_list(list.elems) {
                    elems.push(self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: elem_id,
                        ctx,
                        hir,
                        diags,
                    }));
                }
                let elems_range = hir.alloc_expr_list(elems);
                let ellipsis = list.ellipsis.map(|e| HirListEllipsis {
                    ty: e.ty.map(|ty_id| {
                        self.lower_expr(CueCompilerLowerExprArgs {
                            expr_id: ty_id,
                            ctx,
                            hir,
                            diags,
                        })
                    }),
                    span: e.span,
                });
                hir.alloc_expr(HirExpr::List {
                    elems: elems_range,
                    ellipsis,
                    closed_hash: list.closed_hash,
                    span: list.span,
                })
            }
            ast::Expr::Struct(st) => {
                let struct_id = self.lower_struct(CueCompilerLowerStructArgs {
                    st,
                    ctx,
                    hir,
                    diags,
                });
                hir.alloc_expr(HirExpr::Struct {
                    struct_id,
                    span: st.span,
                })
            }
            ast::Expr::Comprehension(comp) => {
                let comp_id = self.lower_comprehension(CueCompilerLowerComprehensionArgs {
                    comp,
                    ctx,
                    hir,
                    diags,
                });
                hir.alloc_expr(HirExpr::Comprehension {
                    comp_id,
                    span: comp.span,
                })
            }
            ast::Expr::Paren { inner, .. } => self.lower_expr(CueCompilerLowerExprArgs {
                expr_id: *inner,
                ctx,
                hir,
                diags,
            }),
            ast::Expr::Selector { base, sel, span } => {
                let lowered_base = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *base,
                    ctx,
                    hir,
                    diags,
                });
                let label = match *sel {
                    ast::Selector::Ident(ident) => {
                        let name_str = ctx.ast.str(ident.name);
                        intern_field_ident_label(name_str, ctx.pkg_id, hir.interner_mut())
                    }
                    ast::Selector::String(str_lit) => {
                        let s = decode_string_lit(&str_lit, ctx.ast, diags);
                        hir.interner_mut()
                            .intern_label(&s, LabelKind::Regular, None)
                    }
                };
                hir.alloc_expr(HirExpr::Selector {
                    base: lowered_base,
                    label,
                    span: *span,
                })
            }
            ast::Expr::Index { base, index, span } => {
                let lowered_base = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *base,
                    ctx,
                    hir,
                    diags,
                });
                let lowered_idx = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *index,
                    ctx,
                    hir,
                    diags,
                });
                hir.alloc_expr(HirExpr::Index {
                    base: lowered_base,
                    index: lowered_idx,
                    span: *span,
                })
            }
            ast::Expr::Slice {
                base,
                low,
                high,
                span,
            } => {
                let lowered_base = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *base,
                    ctx,
                    hir,
                    diags,
                });
                let lowered_low = low.map(|l| {
                    self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: l,
                        ctx,
                        hir,
                        diags,
                    })
                });
                let lowered_high = high.map(|h| {
                    self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: h,
                        ctx,
                        hir,
                        diags,
                    })
                });
                hir.alloc_expr(HirExpr::Slice {
                    base: lowered_base,
                    low: lowered_low,
                    high: lowered_high,
                    span: *span,
                })
            }
            ast::Expr::Call {
                func,
                args,
                ellipsis,
                span,
            } => {
                let lowered_func = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *func,
                    ctx,
                    hir,
                    diags,
                });
                let mut lowered_args: SmallVec<[HirExprId; 4]> = SmallVec::new();
                for &arg_id in ctx.ast.expr_list(*args) {
                    lowered_args.push(self.lower_expr(CueCompilerLowerExprArgs {
                        expr_id: arg_id,
                        ctx,
                        hir,
                        diags,
                    }));
                }
                let args_range = hir.alloc_expr_list(lowered_args);
                hir.alloc_expr(HirExpr::Call {
                    func: lowered_func,
                    args: args_range,
                    ellipsis: *ellipsis,
                    span: *span,
                })
            }
            ast::Expr::Unary { op, expr, span, .. } => {
                let lowered_inner = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *expr,
                    ctx,
                    hir,
                    diags,
                });
                match *op {
                    ast::UnaryOp::Plus => hir.alloc_expr(HirExpr::Unary {
                        op: HirUnaryOp::Plus,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Neg => hir.alloc_expr(HirExpr::Unary {
                        op: HirUnaryOp::Neg,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Not => hir.alloc_expr(HirExpr::Unary {
                        op: HirUnaryOp::Not,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Default => {
                        emit_error(EmitErrorArgs {
                            diags,
                            code: E_MISPLACED_DEFAULT,
                            span: *span,
                            message: "preference mark '*' not allowed at this position",
                        });
                        hir.alloc_expr(HirExpr::Error(*span))
                    }
                    ast::UnaryOp::Lt => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Lt,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Le => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Le,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Gt => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Gt,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Ge => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Ge,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Ne => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Ne,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::Match => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::Match,
                        expr: lowered_inner,
                        span: *span,
                    }),
                    ast::UnaryOp::NotMatch => hir.alloc_expr(HirExpr::Bound {
                        op: BoundOp::NotMatch,
                        expr: lowered_inner,
                        span: *span,
                    }),
                }
            }
            ast::Expr::Binary {
                op, lhs, rhs, span, ..
            } => {
                if *op == ast::BinaryOp::Or {
                    let mut arms: SmallVec<[HirDisjunctionArm; 4]> = SmallVec::new();
                    self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                        expr_id: *lhs,
                        is_default: false,
                        allow_paren_for_default: false,
                        ctx,
                        hir,
                        diags,
                        arms: &mut arms,
                    });
                    self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                        expr_id: *rhs,
                        is_default: false,
                        allow_paren_for_default: false,
                        ctx,
                        hir,
                        diags,
                        arms: &mut arms,
                    });
                    let has_defaults = arms.iter().any(|a| a.is_default);
                    let arms_range = hir.alloc_disjunction_arms(arms);
                    return hir.alloc_expr(HirExpr::Disjunction {
                        arms: arms_range,
                        has_defaults,
                        span: *span,
                    });
                }

                let lowered_lhs = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *lhs,
                    ctx,
                    hir,
                    diags,
                });
                let lowered_rhs = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *rhs,
                    ctx,
                    hir,
                    diags,
                });
                hir.alloc_expr(HirExpr::Binary {
                    op: map_binary_op(*op),
                    lhs: lowered_lhs,
                    rhs: lowered_rhs,
                    span: *span,
                })
            }
            ast::Expr::Postfix { op, expr, span, .. } => {
                let inner = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *expr,
                    ctx,
                    hir,
                    diags,
                });
                match *op {
                    ast::PostfixOp::Ellipsis => hir.alloc_expr(HirExpr::PostfixOpen {
                        expr: inner,
                        span: *span,
                    }),
                    ast::PostfixOp::Optional => hir.alloc_expr(HirExpr::PostfixOptional {
                        expr: inner,
                        span: *span,
                    }),
                }
            }
            ast::Expr::Alias { value, span, .. } => {
                emit_error(EmitErrorArgs {
                    diags,
                    code: E_INVALID_ALIAS,
                    span: *span,
                    message: "alias binding is not allowed in this expression position",
                });
                self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id: *value,
                    ctx,
                    hir,
                    diags,
                })
            }
            ast::Expr::Bad(span) => hir.alloc_expr(HirExpr::Error(*span)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_disjunction_arms<D: DiagnosticSink>(
        &mut self,
        CueCompilerCollectDisjunctionArmsArgs {
            expr_id,
            is_default,
            allow_paren_for_default,
            ctx,
            hir,
            diags,
            arms,
        }: CueCompilerCollectDisjunctionArmsArgs<'_, '_, '_, '_, '_, D>,
    ) {
        match ctx.ast.expr(expr_id) {
            ast::Expr::Binary {
                op: ast::BinaryOp::Or,
                lhs,
                rhs,
                ..
            } => {
                self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                    expr_id: *lhs,
                    is_default,
                    allow_paren_for_default: false,
                    ctx,
                    hir,
                    diags,
                    arms,
                });
                self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                    expr_id: *rhs,
                    is_default,
                    allow_paren_for_default: false,
                    ctx,
                    hir,
                    diags,
                    arms,
                });
            }
            ast::Expr::Unary {
                op: ast::UnaryOp::Default,
                expr: inner,
                ..
            } => {
                self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                    expr_id: *inner,
                    is_default: true,
                    allow_paren_for_default: true,
                    ctx,
                    hir,
                    diags,
                    arms,
                });
            }
            ast::Expr::Paren { inner, .. } if allow_paren_for_default => {
                self.collect_disjunction_arms(CueCompilerCollectDisjunctionArmsArgs {
                    expr_id: *inner,
                    is_default,
                    allow_paren_for_default: true,
                    ctx,
                    hir,
                    diags,
                    arms,
                });
            }
            other => {
                let span = other.span();
                let lowered = self.lower_expr(CueCompilerLowerExprArgs {
                    expr_id,
                    ctx,
                    hir,
                    diags,
                });
                arms.push(HirDisjunctionArm {
                    is_default,
                    expr: lowered,
                    span,
                });
            }
        }
    }
}

#[inline]
fn intern_field_ident_label(name: &str, pkg_id: PkgId, interner: &mut FxInterner) -> LabelId {
    if name.starts_with("_#") {
        interner.intern_label(name, LabelKind::HiddenDefinition, Some(pkg_id))
    } else if name.starts_with('#') {
        interner.intern_label(name, LabelKind::Definition, None)
    } else if name.starts_with('_') && name != "_" {
        interner.intern_label(name, LabelKind::Hidden, Some(pkg_id))
    } else {
        interner.intern_label(name, LabelKind::Regular, None)
    }
}

struct LowerAttrArgs<'a0, 'a1> {
    attr_id: ast::AttrId,
    target: AttrTarget,
    ast: &'a0 AstArena,
    hir: &'a1 mut HirArena,
}

#[inline]
fn lower_attr(
    LowerAttrArgs {
        attr_id,
        target,
        ast,
        hir,
    }: LowerAttrArgs<'_, '_>,
) -> HirAttrId {
    let attr = ast.attr(attr_id);
    let name = hir.intern_str(ast.str(attr.name));
    let body = hir.intern_str(ast.str(attr.body));
    let raw = hir.intern_str(ast.str(attr.raw));
    hir.alloc_attr(HirAttr {
        name,
        body,
        raw,
        target,
        span: attr.span,
    })
}

struct LowerNumberArgs<'a0, 'a1, 'a2, 'a3, D: DiagnosticSink> {
    raw: &'a0 str,
    span: Span,
    kind: &'a1 str,
    hir: &'a2 mut HirArena,
    diags: &'a3 mut D,
}

fn lower_number<D: DiagnosticSink>(
    LowerNumberArgs {
        raw,
        span,
        kind,
        hir,
        diags,
    }: LowerNumberArgs<'_, '_, '_, '_, D>,
) -> HirExprId {
    if let Err(err) = check_cue_decimal_range(raw) {
        // A direct reference to the builtin keeps this a field error even if `error` is shadowed.
        let func = hir.alloc_expr(HirExpr::Ref {
            reference: ResolvedRef::Universe(UniverseSymbol::Error),
            span,
        });
        let value = hir.intern_str(&err.to_string());
        let arg = hir.alloc_expr(HirExpr::String { value, span });
        let args = hir.alloc_expr_list([arg]);
        return hir.alloc_expr(HirExpr::Call {
            func,
            args,
            ellipsis: None,
            span,
        });
    }
    match parse_cue_number(raw) {
        Ok(CueNumber::Int(value)) => hir.alloc_expr(HirExpr::Int { value, span }),
        Ok(CueNumber::Float(value)) => hir.alloc_expr(HirExpr::Float { value, span }),
        Err(err) => {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_NUMBER,
                span,
                message: format!("invalid {kind} literal '{raw}': {err}"),
            });
            hir.alloc_expr(HirExpr::Error(span))
        }
    }
}

fn decode_string_lit<D: DiagnosticSink>(
    lit: &ast::StringLit,
    ast: &AstArena,
    diags: &mut D,
) -> String {
    if lit.value != StrId::INVALID {
        return ast.str(lit.value).to_owned();
    }
    let raw = ast.str(lit.raw);
    match literal::unquote_string(raw) {
        Ok(s) => s,
        Err(err) => {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_LITERAL,
                span: lit.span,
                message: format!("invalid string literal: {err}"),
            });
            String::new()
        }
    }
}

fn decode_bytes_lit<D: DiagnosticSink>(
    lit: &ast::BytesLit,
    ast: &AstArena,
    diags: &mut D,
) -> Vec<u8> {
    if !lit.value.is_empty() {
        return ast.bytes(lit.value).to_vec();
    }
    let raw = ast.str(lit.raw);
    if raw.is_empty() || raw == "''" {
        return Vec::new();
    }
    match literal::unquote_bytes(raw) {
        Ok(bytes) => bytes,
        Err(err) => {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_LITERAL,
                span: lit.span,
                message: format!("invalid bytes literal: {err}"),
            });
            Vec::new()
        }
    }
}

fn infer_import_pkg_name(path: &str) -> Option<&str> {
    let last = path.rsplit('/').next()?;
    let base = match last.rfind('@') {
        Some(idx) => &last[..idx],
        None => last,
    };
    if base.is_empty() || base.contains('.') {
        return None;
    }
    let mut chars = base.chars();
    let first = chars.next()?;
    if !(first == '_' || first == '$' || first.is_alphabetic()) {
        return None;
    }
    if chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric()) {
        Some(base)
    } else {
        None
    }
}

#[inline]
fn map_binary_op(op: ast::BinaryOp) -> HirBinaryOp {
    match op {
        ast::BinaryOp::Or => unreachable!("BinaryOp::Or handled via Disjunction"),
        ast::BinaryOp::And => HirBinaryOp::And,
        ast::BinaryOp::LogOr => HirBinaryOp::LogOr,
        ast::BinaryOp::LogAnd => HirBinaryOp::LogAnd,
        ast::BinaryOp::Eq => HirBinaryOp::Eq,
        ast::BinaryOp::Ne => HirBinaryOp::Ne,
        ast::BinaryOp::Lt => HirBinaryOp::Lt,
        ast::BinaryOp::Le => HirBinaryOp::Le,
        ast::BinaryOp::Gt => HirBinaryOp::Gt,
        ast::BinaryOp::Ge => HirBinaryOp::Ge,
        ast::BinaryOp::Match => HirBinaryOp::Match,
        ast::BinaryOp::NotMatch => HirBinaryOp::NotMatch,
        ast::BinaryOp::Add => HirBinaryOp::Add,
        ast::BinaryOp::Sub => HirBinaryOp::Sub,
        ast::BinaryOp::Mul => HirBinaryOp::Mul,
        ast::BinaryOp::Div => HirBinaryOp::Div,
    }
}
