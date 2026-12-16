//! Lexical, file, package, and universe scope resolution for CUE HIR compilation.

use rscue_core::{DiagnosticSink, FileId, FxInterner, Interner, LabelId, PkgId, Span, StrId};
use rustc_hash::FxHashMap;

use crate::error::{
    E_DUPLICATE_BINDING, E_FIELD_ALIAS_CONFLICT, E_INVALID_BINDING, EmitErrorArgs,
    EmitErrorWithPrevArgs, emit_error, emit_error_with_prev,
};
use crate::hir::{ResolvedRef, UniverseSymbol};

/// Classification of a lexical scope frame on the resolver stack.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    /// Package-level root scope combining package-wide fields and active file block bindings.
    PackageRoot,
    /// A list binds self but adds no lexical field or let bindings.
    List,
    /// Struct literal `{ ... }` or desugared shorthand nested struct.
    Struct,
    /// Comprehension clause introducing bindings (`for`, `let`, or `try name = expr`).
    ComprehensionClause,
    /// Inner scope of a pattern constraint `[pat]: val` binding `[X=pat]` / `~V` / `~(K, V)`.
    Pattern,
    /// Inner scope of a field value alias (`field: X=expr`).
    ValueAlias,
}

/// Outcome of declaring an identifier in a scope block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DeclareOutcome {
    /// Successfully bound in the active scope.
    Bound,
    /// Blank identifier `_` was ignored (no binding created).
    Blank,
    /// Conflicting or duplicate non-field declaration (diagnostic emitted).
    Conflict,
}

/// Arguments for [`declare_import`].
pub struct ScopeResolverDeclareImportArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `import_id` argument.
    pub import_id: u32,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Arguments for [`mark_file_field`].
pub struct ScopeResolverMarkFileFieldArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Arguments for [`declare_field`].
pub struct ScopeResolverDeclareFieldArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `label` argument.
    pub label: LabelId,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Arguments for [`declare_let`].
pub struct ScopeResolverDeclareLetArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Arguments for [`declare_binder_allow_blank`].
pub struct ScopeResolverDeclareBinderAllowBlankArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `is_alias` argument.
    pub is_alias: bool,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Arguments for [`declare_alias`].
pub struct ScopeResolverDeclareAliasArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `name` argument.
    pub name: StrId,
    /// The `span` argument.
    pub span: Span,
    /// The `interner` argument.
    pub interner: &'a0 FxInterner,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Trait managing lexical, file, package, and universe scopes during HIR compilation.
///
/// Designed for static dispatch (`<R: ScopeResolver>`) on hot compiler paths.
pub trait ScopeResolver {
    /// Resets resolver state and enters the package root scope for `pkg_id`.
    fn begin_package(&mut self, pkg_id: PkgId);

    /// Registers a package-scoped field label in the current package root (Pass 1).
    fn declare_package_field(&mut self, name: StrId, label: LabelId, span: Span);

    /// Begins a file block within the current package (clearing any previous file's
    /// file-scoped imports, top-level `let`s, and top-level aliases).
    fn begin_file(&mut self, file_id: FileId);

    /// Ends the current file block, clearing file-scoped bindings.
    fn end_file(&mut self);

    /// Declares a file-scoped import in the active file block.
    fn declare_import<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverDeclareImportArgs<'_, '_, D>,
    ) -> DeclareOutcome;

    /// Marks that the active file contains a top-level identifier field with `name`
    /// (detecting same-file conflicts with file-scoped imports, `let`s, or aliases).
    fn mark_file_field<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverMarkFileFieldArgs<'_, '_, D>,
    );

    /// Pushes a new lexical block frame onto the scope stack.
    fn push_scope(&mut self, kind: ScopeKind);

    /// Pops the innermost lexical block frame from the scope stack.
    fn pop_scope(&mut self);

    /// Declares an identifier-bound field in the innermost scope.
    fn declare_field<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverDeclareFieldArgs<'_, '_, D>,
    ) -> DeclareOutcome;

    /// Declares a `let` or comprehension binder in the innermost scope, returning its slot.
    fn declare_let<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverDeclareLetArgs<'_, '_, D>,
    ) -> Option<u32>;

    /// Declares a blank-permitting comprehension/pattern binder (`_` allowed as no-op).
    fn declare_binder_allow_blank<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverDeclareBinderAllowBlankArgs<'_, '_, D>,
    ) -> Option<u32>;

    /// Declares an `alias` binding in the innermost scope, returning its allocated slot.
    fn declare_alias<D: DiagnosticSink>(
        &mut self,
        args: ScopeResolverDeclareAliasArgs<'_, '_, D>,
    ) -> Option<u32>;

    /// Temporarily hides `name` (and optional second name `name2`) in the innermost scope
    /// while lowering its own RHS or label expression (preventing `let x = x + 1` or
    /// `(K)~(K, V)` from self-referencing).
    fn set_hidden_in_current(&mut self, name: Option<StrId>, name2: Option<StrId>);

    /// Returns `true` if `name` is declared in the innermost struct/package block.
    fn is_declared_in_current_struct(&self, name: StrId) -> bool;

    /// Resolves an identifier expression across lexical scopes, file block, package block,
    /// and universe symbols.
    fn resolve_ident(&self, name: &str, name_id: StrId) -> Option<ResolvedRef>;

    /// Resolves a predeclared universe identifier (including `__*` reserved forms).
    fn resolve_universe(&self, name: &str) -> Option<UniverseSymbol>;
}

#[derive(Copy, Clone, Debug)]
enum ScopeEntry {
    Field { label: LabelId, span: Span },
    Let { slot: u32, span: Span },
    Alias { slot: u32, span: Span },
}

enum BindingConflict {
    Import(Span),
    Let(Span),
    Alias(Span),
    Field(Span),
}

#[derive(Clone, Debug)]
struct ScopeFrame {
    kind: ScopeKind,
    bindings: FxHashMap<StrId, ScopeEntry>,
    // File-block tables (active only when `kind == ScopeKind::PackageRoot`)
    file_imports: FxHashMap<StrId, (u32, Span)>,
    file_lets: FxHashMap<StrId, (u32, Span)>,
    file_aliases: FxHashMap<StrId, (u32, Span)>,
    file_fields: FxHashMap<StrId, Span>,
    next_let_slot: u32,
    next_alias_slot: u32,
    hidden_in_current: (Option<StrId>, Option<StrId>),
}

impl ScopeFrame {
    fn binding_conflict(&self, name: StrId) -> Option<BindingConflict> {
        if self.kind == ScopeKind::PackageRoot {
            if let Some(&(_, span)) = self.file_imports.get(&name) {
                return Some(BindingConflict::Import(span));
            }
            if let Some(&(_, span)) = self.file_lets.get(&name) {
                return Some(BindingConflict::Let(span));
            }
            if let Some(&(_, span)) = self.file_aliases.get(&name) {
                return Some(BindingConflict::Alias(span));
            }
            return self
                .file_fields
                .get(&name)
                .copied()
                .map(BindingConflict::Field);
        }

        self.bindings.get(&name).map(|entry| match *entry {
            ScopeEntry::Field { span, .. } => BindingConflict::Field(span),
            ScopeEntry::Let { span, .. } => BindingConflict::Let(span),
            ScopeEntry::Alias { span, .. } => BindingConflict::Alias(span),
        })
    }

    fn new(kind: ScopeKind) -> Self {
        Self {
            kind,
            bindings: FxHashMap::default(),
            file_imports: FxHashMap::default(),
            file_lets: FxHashMap::default(),
            file_aliases: FxHashMap::default(),
            file_fields: FxHashMap::default(),
            next_let_slot: 0,
            next_alias_slot: 0,
            hidden_in_current: (None, None),
        }
    }

    fn reset_for_reuse(&mut self, kind: ScopeKind) {
        self.kind = kind;
        self.bindings.clear();
        self.file_imports.clear();
        self.file_lets.clear();
        self.file_aliases.clear();
        self.file_fields.clear();
        self.next_let_slot = 0;
        self.next_alias_slot = 0;
        self.hidden_in_current = (None, None);
    }
}

/// Default [`ScopeResolver`] implementing full CUE lexical, file, package, and universe scoping.
#[derive(Clone, Debug, Default)]
pub struct CueScopeResolver {
    pkg_id: PkgId,
    active_file: Option<FileId>,
    frames: Vec<ScopeFrame>,
    /// Recycled frame pool eliminating heap churn across nested structs/clauses.
    pool: Vec<ScopeFrame>,
}

impl CueScopeResolver {
    /// Creates a new [`CueScopeResolver`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            pkg_id: PkgId::ROOT,
            active_file: None,
            frames: Vec::with_capacity(16),
            pool: Vec::with_capacity(16),
        }
    }

    fn alloc_frame(&mut self, kind: ScopeKind) -> ScopeFrame {
        if let Some(mut recycled) = self.pool.pop() {
            recycled.reset_for_reuse(kind);
            recycled
        } else {
            ScopeFrame::new(kind)
        }
    }

    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn current_frame_mut(&mut self) -> &mut ScopeFrame {
        self.frames
            .last_mut()
            .expect("ScopeResolver frame stack is empty")
    }

    #[inline]
    fn current_frame(&self) -> Option<&ScopeFrame> {
        self.frames.last()
    }
}

impl ScopeResolver for CueScopeResolver {
    fn begin_package(&mut self, pkg_id: PkgId) {
        while let Some(frame) = self.frames.pop() {
            self.pool.push(frame);
        }
        self.pkg_id = pkg_id;
        self.active_file = None;
        let root = self.alloc_frame(ScopeKind::PackageRoot);
        self.frames.push(root);
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn declare_package_field(&mut self, name: StrId, label: LabelId, span: Span) {
        let root = self
            .frames
            .first_mut()
            .expect("begin_package must be called before declare_package_field");
        debug_assert_eq!(root.kind, ScopeKind::PackageRoot);
        root.bindings
            .entry(name)
            .or_insert(ScopeEntry::Field { label, span });
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn begin_file(&mut self, file_id: FileId) {
        self.active_file = Some(file_id);
        let root = self
            .frames
            .first_mut()
            .expect("begin_package must be called before begin_file");
        debug_assert_eq!(root.kind, ScopeKind::PackageRoot);
        root.file_imports.clear();
        root.file_lets.clear();
        root.file_aliases.clear();
        root.file_fields.clear();
        root.hidden_in_current = (None, None);
    }

    fn end_file(&mut self) {
        self.active_file = None;
        if let Some(root) = self.frames.first_mut() {
            root.file_imports.clear();
            root.file_lets.clear();
            root.file_aliases.clear();
            root.file_fields.clear();
            root.hidden_in_current = (None, None);
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn declare_import<D: DiagnosticSink>(
        &mut self,
        ScopeResolverDeclareImportArgs {
            name,
            import_id,
            span,
            interner,
            diags,
        }: ScopeResolverDeclareImportArgs<'_, '_, D>,
    ) -> DeclareOutcome {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_BINDING,
                span,
                message: "cannot use '_' as imported package name",
            });
            return DeclareOutcome::Conflict;
        }
        let root = self
            .frames
            .first_mut()
            .expect("begin_package must be called before declare_import");
        if let Some(&(_, prev_span)) = root.file_imports.get(&name) {
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code: E_DUPLICATE_BINDING,
                span,
                message: format!("import '{name_str}' redeclared in the same file"),
                prev_span,
                prev_message: "previously imported here",
            });
            return DeclareOutcome::Conflict;
        }
        if let Some(&(_, prev_span)) = root.file_lets.get(&name) {
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code: E_DUPLICATE_BINDING,
                span,
                message: format!("import '{name_str}' conflicts with top-level let declaration"),
                prev_span,
                prev_message: "previous let declared here",
            });
            return DeclareOutcome::Conflict;
        }
        if let Some(&(_, prev_span)) = root.file_aliases.get(&name) {
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code: E_DUPLICATE_BINDING,
                span,
                message: format!("import '{name_str}' conflicts with top-level alias"),
                prev_span,
                prev_message: "previous alias declared here",
            });
            return DeclareOutcome::Conflict;
        }
        if let Some(&prev_span) = root.file_fields.get(&name) {
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code: E_FIELD_ALIAS_CONFLICT,
                span,
                message: format!("'{name_str}' redeclared as imported package name"),
                prev_span,
                prev_message: "field previously declared here",
            });
            return DeclareOutcome::Conflict;
        }
        root.file_imports.insert(name, (import_id, span));
        DeclareOutcome::Bound
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn mark_file_field<D: DiagnosticSink>(
        &mut self,
        ScopeResolverMarkFileFieldArgs {
            name,
            span,
            interner,
            diags,
        }: ScopeResolverMarkFileFieldArgs<'_, '_, D>,
    ) {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            return;
        }
        let root = self
            .frames
            .first_mut()
            .expect("begin_package must be called before mark_file_field");
        if let Some(&(_, prev_span)) = root.file_imports.get(&name) {
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code: E_FIELD_ALIAS_CONFLICT,
                span,
                message: format!(
                    "cannot declare both field and import with name '{name_str}' in the same file"
                ),
                prev_span,
                prev_message: "imported here",
            });
            return;
        }
        root.file_fields.entry(name).or_insert(span);
    }

    fn push_scope(&mut self, kind: ScopeKind) {
        let frame = self.alloc_frame(kind);
        self.frames.push(frame);
    }

    fn pop_scope(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.pool.push(frame);
        }
    }

    fn declare_field<D: DiagnosticSink>(
        &mut self,
        ScopeResolverDeclareFieldArgs {
            name,
            label,
            span,
            interner,
            diags,
        }: ScopeResolverDeclareFieldArgs<'_, '_, D>,
    ) -> DeclareOutcome {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_BINDING,
                span,
                message: "cannot use '_' as label",
            });
            return DeclareOutcome::Conflict;
        }
        let frame = self.current_frame_mut();
        if frame.kind == ScopeKind::PackageRoot {
            if let Some(&(_, prev_span)) = frame.file_imports.get(&name) {
                emit_error_with_prev(EmitErrorWithPrevArgs {
                    diags,
                    code: E_FIELD_ALIAS_CONFLICT,
                    span,
                    message: format!(
                        "cannot declare both field and import with name '{name_str}' in the same file"
                    ),
                    prev_span,
                    prev_message: "imported here",
                });
                return DeclareOutcome::Conflict;
            }
            if let Some(&(_, prev_span)) = frame.file_lets.get(&name) {
                emit_error_with_prev(EmitErrorWithPrevArgs {
                    diags,
                    code: E_FIELD_ALIAS_CONFLICT,
                    span,
                    message: format!(
                        "cannot have both let and field with name '{name_str}' in the same file"
                    ),
                    prev_span,
                    prev_message: "let declared here",
                });
                return DeclareOutcome::Conflict;
            }
            if let Some(&(_, prev_span)) = frame.file_aliases.get(&name) {
                emit_error_with_prev(EmitErrorWithPrevArgs {
                    diags,
                    code: E_FIELD_ALIAS_CONFLICT,
                    span,
                    message: format!(
                        "cannot have both alias and field with name '{name_str}' in the same file"
                    ),
                    prev_span,
                    prev_message: "alias declared here",
                });
                return DeclareOutcome::Conflict;
            }
            frame.file_fields.entry(name).or_insert(span);
            frame
                .bindings
                .entry(name)
                .or_insert(ScopeEntry::Field { label, span });
            return DeclareOutcome::Bound;
        }

        match frame.bindings.get(&name).copied() {
            None => {
                frame
                    .bindings
                    .insert(name, ScopeEntry::Field { label, span });
                DeclareOutcome::Bound
            }
            Some(ScopeEntry::Field { .. }) => DeclareOutcome::Bound,
            Some(
                ScopeEntry::Let {
                    span: prev_span, ..
                }
                | ScopeEntry::Alias {
                    span: prev_span, ..
                },
            ) => {
                emit_error_with_prev(EmitErrorWithPrevArgs {
                    diags,
                    code: E_FIELD_ALIAS_CONFLICT,
                    span,
                    message: format!(
                        "cannot have both alias/let and field with name '{name_str}' in same scope"
                    ),
                    prev_span,
                    prev_message: "previous declaration here",
                });
                DeclareOutcome::Conflict
            }
        }
    }

    fn declare_let<D: DiagnosticSink>(
        &mut self,
        ScopeResolverDeclareLetArgs {
            name,
            span,
            interner,
            diags,
        }: ScopeResolverDeclareLetArgs<'_, '_, D>,
    ) -> Option<u32> {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_BINDING,
                span,
                message: "cannot use '_' as alias or let clause",
            });
            return None;
        }
        self.declare_let_inner(CueScopeResolverDeclareLetInnerArgs {
            name,
            name_str,
            span,
            diags,
        })
    }

    fn declare_binder_allow_blank<D: DiagnosticSink>(
        &mut self,
        ScopeResolverDeclareBinderAllowBlankArgs {
            name,
            is_alias,
            span,
            interner,
            diags,
        }: ScopeResolverDeclareBinderAllowBlankArgs<'_, '_, D>,
    ) -> Option<u32> {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            return None;
        }
        if is_alias {
            self.declare_alias_inner(CueScopeResolverDeclareAliasInnerArgs {
                name,
                name_str,
                span,
                diags,
            })
        } else {
            self.declare_let_inner(CueScopeResolverDeclareLetInnerArgs {
                name,
                name_str,
                span,
                diags,
            })
        }
    }

    fn declare_alias<D: DiagnosticSink>(
        &mut self,
        ScopeResolverDeclareAliasArgs {
            name,
            span,
            interner,
            diags,
        }: ScopeResolverDeclareAliasArgs<'_, '_, D>,
    ) -> Option<u32> {
        let name_str = interner.resolve_str(name);
        if name_str == "_" {
            emit_error(EmitErrorArgs {
                diags,
                code: E_INVALID_BINDING,
                span,
                message: "cannot use '_' as alias",
            });
            return None;
        }
        self.declare_alias_inner(CueScopeResolverDeclareAliasInnerArgs {
            name,
            name_str,
            span,
            diags,
        })
    }

    fn set_hidden_in_current(&mut self, name: Option<StrId>, name2: Option<StrId>) {
        if let Some(frame) = self.frames.last_mut() {
            frame.hidden_in_current = (name, name2);
        }
    }

    fn is_declared_in_current_struct(&self, name: StrId) -> bool {
        let Some(frame) = self.current_frame() else {
            return false;
        };
        if frame.hidden_in_current.0 == Some(name) || frame.hidden_in_current.1 == Some(name) {
            return false;
        }
        match frame.kind {
            ScopeKind::PackageRoot => {
                frame.bindings.contains_key(&name)
                    || frame.file_lets.contains_key(&name)
                    || frame.file_aliases.contains_key(&name)
                    || frame.file_imports.contains_key(&name)
            }
            ScopeKind::Struct => frame.bindings.contains_key(&name),
            _ => false,
        }
    }

    fn resolve_ident(&self, name: &str, name_id: StrId) -> Option<ResolvedRef> {
        if name.starts_with("__") {
            return self.resolve_universe(name).map(ResolvedRef::Universe);
        }

        let len = self.frames.len();
        let frames = self.frames.iter().rev().enumerate();
        for (rev_idx, frame) in frames {
            let depth = u16::try_from(rev_idx).unwrap_or(u16::MAX);
            let is_hidden = frame.hidden_in_current.0 == Some(name_id)
                || frame.hidden_in_current.1 == Some(name_id);

            if frame.kind == ScopeKind::PackageRoot {
                if !is_hidden {
                    if let Some(&(import_id, _)) = frame.file_imports.get(&name_id) {
                        return Some(ResolvedRef::Import { import_id });
                    }
                    if let Some(&(slot, _)) = frame.file_lets.get(&name_id) {
                        return Some(ResolvedRef::Let { depth, slot });
                    }
                    if let Some(&(slot, _)) = frame.file_aliases.get(&name_id) {
                        return Some(ResolvedRef::Alias { depth, slot });
                    }
                }
                // Package-level fields are only skipped when `hidden_in_current` hides a
                // same-file declaration; sibling-file fields remain visible.
                if !(is_hidden && frame.file_fields.contains_key(&name_id))
                    && let Some(&ScopeEntry::Field { label, .. }) = frame.bindings.get(&name_id)
                {
                    return Some(ResolvedRef::Field { depth, label });
                }
                let _ = len;
                continue;
            }

            if is_hidden {
                continue;
            }
            if let Some(&entry) = frame.bindings.get(&name_id) {
                return Some(match entry {
                    ScopeEntry::Field { label, .. } => ResolvedRef::Field { depth, label },
                    ScopeEntry::Let { slot, .. } => ResolvedRef::Let { depth, slot },
                    ScopeEntry::Alias { slot, .. } => ResolvedRef::Alias { depth, slot },
                });
            }
        }

        self.resolve_universe(name).map(ResolvedRef::Universe)
    }

    #[inline]
    fn resolve_universe(&self, name: &str) -> Option<UniverseSymbol> {
        UniverseSymbol::lookup(name)
    }
}

struct CueScopeResolverDeclareLetInnerArgs<'a0, 'a1, D: DiagnosticSink> {
    name: StrId,
    name_str: &'a0 str,
    span: Span,
    diags: &'a1 mut D,
}

struct CueScopeResolverDeclareAliasInnerArgs<'a0, 'a1, D: DiagnosticSink> {
    name: StrId,
    name_str: &'a0 str,
    span: Span,
    diags: &'a1 mut D,
}

impl CueScopeResolver {
    fn declare_let_inner<D: DiagnosticSink>(
        &mut self,
        CueScopeResolverDeclareLetInnerArgs {
            name,
            name_str,
            span,
            diags,
        }: CueScopeResolverDeclareLetInnerArgs<'_, '_, D>,
    ) -> Option<u32> {
        let frame = self.current_frame_mut();
        let file_scope = frame.kind == ScopeKind::PackageRoot;
        if let Some(conflict) = frame.binding_conflict(name) {
            let (code, message, prev_span, note) = match conflict {
                BindingConflict::Import(prev_span) => (
                    E_DUPLICATE_BINDING,
                    format!("let '{name_str}' conflicts with imported package '{name_str}'"),
                    prev_span,
                    "imported here",
                ),
                BindingConflict::Alias(prev_span) if file_scope => (
                    E_DUPLICATE_BINDING,
                    format!("let '{name_str}' conflicts with alias '{name_str}' in the same scope"),
                    prev_span,
                    "previous alias here",
                ),
                BindingConflict::Let(prev_span) | BindingConflict::Alias(prev_span) => (
                    E_DUPLICATE_BINDING,
                    format!("let '{name_str}' redeclared in the same scope"),
                    prev_span,
                    "previously declared here",
                ),
                BindingConflict::Field(prev_span) => (
                    E_FIELD_ALIAS_CONFLICT,
                    format!(
                        "cannot have both alias/let and field with name '{name_str}' in same scope"
                    ),
                    prev_span,
                    "field declared here",
                ),
            };
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code,
                span,
                message,
                prev_span,
                prev_message: note,
            });
            return None;
        }

        let slot = frame.next_let_slot;
        frame.next_let_slot += 1;
        if file_scope {
            frame.file_lets.insert(name, (slot, span));
        } else {
            frame.bindings.insert(name, ScopeEntry::Let { slot, span });
        }
        Some(slot)
    }

    fn declare_alias_inner<D: DiagnosticSink>(
        &mut self,
        CueScopeResolverDeclareAliasInnerArgs {
            name,
            name_str,
            span,
            diags,
        }: CueScopeResolverDeclareAliasInnerArgs<'_, '_, D>,
    ) -> Option<u32> {
        let frame = self.current_frame_mut();
        let file_scope = frame.kind == ScopeKind::PackageRoot;
        if let Some(conflict) = frame.binding_conflict(name) {
            let (code, message, prev_span, note) = match conflict {
                BindingConflict::Import(prev_span) => (
                    E_DUPLICATE_BINDING,
                    format!("alias '{name_str}' conflicts with imported package '{name_str}'"),
                    prev_span,
                    "imported here",
                ),
                BindingConflict::Let(prev_span) if file_scope => (
                    E_DUPLICATE_BINDING,
                    format!("alias '{name_str}' conflicts with let '{name_str}' in the same scope"),
                    prev_span,
                    "let declared here",
                ),
                BindingConflict::Alias(prev_span) if file_scope => (
                    E_DUPLICATE_BINDING,
                    format!("alias '{name_str}' redeclared in the same scope"),
                    prev_span,
                    "previous alias here",
                ),
                BindingConflict::Let(prev_span) | BindingConflict::Alias(prev_span) => (
                    E_DUPLICATE_BINDING,
                    format!("alias '{name_str}' redeclared in the same scope"),
                    prev_span,
                    "previously declared here",
                ),
                BindingConflict::Field(prev_span) => (
                    E_FIELD_ALIAS_CONFLICT,
                    format!(
                        "cannot have both alias and field with name '{name_str}' in same scope"
                    ),
                    prev_span,
                    "field declared here",
                ),
            };
            emit_error_with_prev(EmitErrorWithPrevArgs {
                diags,
                code,
                span,
                message,
                prev_span,
                prev_message: note,
            });
            return None;
        }

        let slot = frame.next_alias_slot;
        frame.next_alias_slot += 1;
        if file_scope {
            frame.file_aliases.insert(name, (slot, span));
        } else {
            frame
                .bindings
                .insert(name, ScopeEntry::Alias { slot, span });
        }
        Some(slot)
    }
}
