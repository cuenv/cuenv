//! High-level evaluation session and public API for `rscue-cli`, `rscue-conformance`, and callers.

use rscue_hir::compile::CompilerCompilePackageArgs;
use rscue_loader::loader::{PackageLoaderLoadArgsArgs, PackageLoaderLoadFilesArgs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rayon::prelude::*;
use rscue_core::{
    CancelToken, Diagnostic, DiagnosticSink, FileId, FileSystem, InMemorySourceMap, Interner,
    LabelId, LabelKind, MemoryFileSystem, OsFileSystem, PkgId, SourceFile, SourceMap,
    VecDiagnosticSink,
};
use rscue_hir::{Compiler, CueCompiler, HirArena, HirExpr, HirExprId, ParsedFile, ResolvedRef};
use rscue_loader::{
    CueModFileParser, CuePackageLoader, DefaultCueLoader, LoadOptions, LoadResult, ModFileParser,
    PackageLoader,
};
use rscue_parser::parse_file;
use rscue_stdlib::{DefaultStdlibRegistry, StdlibRegistry};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::embed::InjectEmbedsInPackageArgs;
use crate::engine::{
    CueEvalEngine, CueEvalEngineAddRootOverlayArgs, CueEvalEngineFromSnapshotArgs,
    CueEvalEngineNewArgs, CueEvalEngineRegisterPackageArgs, EngineSnapshot, TagBinding,
};
use crate::error::EvalError;
use crate::graph::{ResolvedImportEntry, VertexValue};
use crate::traits::Evaluator;
use crate::value_view::{
    EvalNode, EvaluatedValue, FreezeVertexArgs, freeze_vertex, freeze_vertex_for_export,
};

const EXPR_SYNTHETIC_FIELD: &str = "_rscue_eval_expr_";

/// Minimum number of root packages (e.g. from `./...`) before roots are evaluated on
/// parallel worker engines.
const PARALLEL_ROOTS_MIN: usize = 4;

/// Minimum number of unique loaded files before parsing runs in parallel on `rayon`.
const PARALLEL_PARSE_MIN_FILES: usize = 16;

/// Upper bound on worker engines cloned for parallel root evaluation.
const PARALLEL_EVAL_MAX_WORKERS: usize = 16;

/// Stack size for evaluator threads so deep acyclic evaluation chains never overflow.
const EVAL_STACK_SIZE: usize = 32 * 1024 * 1024;

/// Compiled package tuple: `(loaded index, pkg id, hir package, allow embedding siblings)`.
type CompiledPkg = (usize, PkgId, rscue_hir::HirPackageId, bool);

/// A compiled [`RootOverlay`]: the package index of its root, the compiled
/// overlay and the package that scopes its hidden labels.
type CompiledOverlay = (usize, rscue_hir::HirPackageId, PkgId);

/// Configuration controlling package loading, tags, `-e` expression selection, and semantics.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct EvalOptions {
    /// CLI `-t` tags (`key=val` or bare `key`).
    pub tags: Vec<TagBinding>,
    /// Enable `-T` system tag variable injection (`@tag(..., var=os|arch|cwd|...)`).
    pub inject_vars: bool,
    /// Include `*_test.cue` files in main module packages.
    pub include_tests: bool,
    /// Include `*_tool.cue` files in main module packages.
    pub include_tools: bool,
    /// Enforce concrete export semantics (`-c` / concrete export mode).
    pub concrete: bool,
    /// Include definitions and hidden fields when inspecting/exporting (`-a`).
    pub all_definitions: bool,
    /// Optional `-e` CUE expression evaluated inside the primary root package.
    pub expression: Option<String>,
    /// Optional `-p` package name filter/override.
    pub package_name: Option<String>,
    /// When `true`, float bounds (`>1.0`) promote `int` literals (`2 & >1.0 & <3.0 -> 2.0`).
    pub promote_float_bounds: bool,
    /// Optional explicit language version override (e.g. `"v0.14.1"`, `"v0.18.0"`).
    pub language_version_override: Option<String>,
    /// Underlying loader options (`build`, `cache_roots`, `parallel`, etc.).
    pub load_options: LoadOptions,
    /// Skip freeing evaluator arenas after evaluation. Intended for short-lived processes
    /// (the CLI), where the OS reclaims memory at exit far faster than recursive drops.
    pub skip_teardown: bool,
    /// Freeze root values only as far as data exporters (JSON/YAML/text) need: optional
    /// field values and pattern constraints are omitted from the result.
    pub export_data_only: bool,
    /// CUE unified into root packages before they are evaluated.
    pub overlays: Vec<RootOverlay>,
    /// Work out where each concrete scalar was written, for
    /// [`FieldInfo::span`](rscue_core::FieldInfo::span). Costs a pass over the
    /// evaluated values, so it is off unless source positions are wanted.
    pub track_origins: bool,
    /// Stops the evaluation when cancelled: evaluation then returns
    /// [`EvalError::Cancelled`] soon after, and the partial result is dropped.
    /// The default token never cancels.
    pub cancel: CancelToken,
}

/// CUE text unified into one root package before evaluation: a fill of values
/// the sources do not state, such as names derived from where a value sits.
///
/// The text is the body of a CUE file without a package clause. Its hidden
/// fields (`_name`) name the hidden fields of the package `hidden_scope`
/// rather than of the root, so an overlay can set what a schema package
/// declared hidden. Its structure is unified with the root package: lists
/// must have the length the package gives them, and `_` leaves an element
/// untouched.
#[derive(Clone, Debug)]
pub struct RootOverlay {
    /// The index into the loaded roots of the package that receives the overlay.
    pub root: usize,
    /// The canonical key of the package whose hidden fields the overlay names.
    pub hidden_scope: String,
    /// The CUE text.
    pub source: String,
}

/// The `All` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum All {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Concrete` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Concrete {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `InjectVars` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectVars {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Promote` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Promote {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl EvalOptions {
    #[must_use]
    /// Creates a new instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and adds a `-t` tag (`"key=val"` or `"key"`).
    #[must_use]
    pub fn with_tag(mut self, raw: impl AsRef<str>) -> Self {
        self.tags.push(TagBinding::parse(raw.as_ref()));
        self
    }

    /// Sets the tags.
    #[must_use]
    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for t in tags {
            self.tags.push(TagBinding::parse(t.as_ref()));
        }
        self
    }

    #[must_use]
    /// Sets the inject vars.
    pub fn with_inject_vars(mut self, inject_vars: InjectVars) -> Self {
        let inject_vars = matches!(inject_vars, InjectVars::Yes);
        self.inject_vars = inject_vars;
        self
    }

    /// Sets the expr.
    #[must_use]
    pub fn with_expr(mut self, expr: impl Into<String>) -> Self {
        self.expression = Some(expr.into());
        self
    }

    /// Sets the package.
    #[must_use]
    pub fn with_package(mut self, pkg: impl Into<String>) -> Self {
        self.package_name = Some(pkg.into());
        self
    }

    #[must_use]
    /// Sets the concrete.
    pub fn with_concrete(mut self, concrete: Concrete) -> Self {
        let concrete = matches!(concrete, Concrete::Yes);
        self.concrete = concrete;
        self
    }

    #[must_use]
    /// Sets the all definitions.
    pub fn with_all_definitions(mut self, all: All) -> Self {
        let all = matches!(all, All::Yes);
        self.all_definitions = all;
        self
    }

    #[must_use]
    /// Sets the promote float bounds.
    pub fn with_promote_float_bounds(mut self, promote: Promote) -> Self {
        let promote = matches!(promote, Promote::Yes);
        self.promote_float_bounds = promote;
        self
    }

    /// Sets the language version.
    #[must_use]
    pub fn with_language_version(mut self, ver: impl Into<String>) -> Self {
        self.language_version_override = Some(ver.into());
        self
    }

    fn effective_load_options(&self) -> LoadOptions {
        let mut opts = self.load_options.clone();
        opts.build.include_tests |= self.include_tests;
        opts.build.include_tools |= self.include_tools;
        for t in &self.tags {
            match t {
                TagBinding::KeyValue { key, value } => {
                    opts.build.tags.push(format!("{key}={value}"));
                }
                TagBinding::Flag { key } => {
                    opts.build.tags.push(key.clone());
                }
            }
        }
        opts
    }
}

/// Result returned by [`CueEvaluator`] / [`EvalSession`].
#[derive(Clone, Debug)]
pub struct EvalOutput {
    /// Primary evaluated value (either primary root package or evaluated `-e` expression).
    pub value: EvaluatedValue,
    /// All evaluated root targets `(canonical_key, value)` when loading patterns such as `./...`.
    pub roots: Vec<(String, EvaluatedValue)>,
    /// Diagnostics collected during loading, parsing, lowering, and evaluation.
    pub diagnostics: Vec<Diagnostic>,
    /// Source map holding all loaded `.cue` files.
    pub source_map: InMemorySourceMap,
}

impl EvalOutput {
    #[inline]
    #[must_use]
    /// Returns whether errors holds.
    pub fn has_errors(&self) -> bool {
        self.value.has_errors()
            || self
                .diagnostics
                .iter()
                .any(|d| d.severity == rscue_core::Severity::Error)
    }
}

/// Reusable CUE evaluator wrapping loader, stdlib registry, and evaluation session.
#[derive(Debug)]
pub struct CueEvaluator {
    stdlib: &'static DefaultStdlibRegistry,
}

impl Default for CueEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// Arguments for [`eval_fs`].
pub struct CueEvaluatorEvalFsArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    /// The `fs` argument.
    pub fs: F,
    /// The `work_dir` argument.
    pub work_dir: &'a0 Path,
    /// The `targets` argument.
    pub targets: &'a1 [&'a2 str],
    /// The `options` argument.
    pub options: &'a3 EvalOptions,
}

/// Arguments for [`eval_files_fs`].
pub struct CueEvaluatorEvalFilesFsArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    /// The `fs` argument.
    pub fs: F,
    /// The `work_dir` argument.
    pub work_dir: &'a0 Path,
    /// The `files` argument.
    pub files: &'a1 [&'a2 Path],
    /// The `options` argument.
    pub options: &'a3 EvalOptions,
}

struct CueEvaluatorEvalFilesInMapArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    fs: F,
    work_dir: &'a0 Path,
    files: &'a1 [&'a2 Path],
    options: &'a3 EvalOptions,
    source_map: InMemorySourceMap,
}

struct CueEvaluatorEvalLoadedWithFsArgs<'a0, 'a1, 'a2, F: FileSystem> {
    loaded: &'a0 LoadResult,
    source_map: InMemorySourceMap,
    diags: VecDiagnosticSink,
    fs: &'a1 F,
    options: &'a2 EvalOptions,
}

impl CueEvaluator {
    #[must_use]
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            stdlib: DefaultStdlibRegistry::shared(),
        }
    }

    /// Evaluates one or more target paths/packages under `work_dir` on the OS filesystem.
    ///
    /// # Errors
    ///
    /// Returns an error if eval dir fails.
    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    pub fn eval_dir(
        &self,
        work_dir: &Path,
        targets: &[&str],
        options: &EvalOptions,
    ) -> Result<EvalOutput, EvalError> {
        let mut loader = DefaultCueLoader::default();
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let load_opts = options.effective_load_options();
        let args = if targets.is_empty() {
            vec!["."]
        } else {
            targets.to_vec()
        };
        let loaded = loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &args,
            options: &load_opts,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        })?;
        self.eval_loaded_with_fs(CueEvaluatorEvalLoadedWithFsArgs {
            loaded: &loaded,
            source_map,
            diags,
            fs: &OsFileSystem,
            options,
        })
    }

    /// Evaluates targets inside any [`FileSystem`] (ideal for [`MemoryFileSystem`] tests).
    ///
    /// # Errors
    ///
    /// Returns an error if eval fs fails.
    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    pub fn eval_fs<F: FileSystem>(
        &self,
        CueEvaluatorEvalFsArgs {
            fs,
            work_dir,
            targets,
            options,
        }: CueEvaluatorEvalFsArgs<'_, '_, '_, '_, F>,
    ) -> Result<EvalOutput, EvalError> {
        let mut loader = CuePackageLoader::with_offline_fs(fs);
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let load_opts = options.effective_load_options();
        let args = if targets.is_empty() {
            vec!["."]
        } else {
            targets.to_vec()
        };
        let loaded = loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &args,
            options: &load_opts,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        })?;
        let fs_ref = loader.fs();
        self.eval_loaded_with_fs(CueEvaluatorEvalLoadedWithFsArgs {
            loaded: &loaded,
            source_map,
            diags,
            fs: fs_ref,
            options,
        })
    }

    /// Evaluates an explicit list of `.cue` files on the OS filesystem.
    ///
    /// # Errors
    ///
    /// Returns an error if eval files fails.
    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    pub fn eval_files(
        &self,
        work_dir: &Path,
        files: &[&Path],
        options: &EvalOptions,
    ) -> Result<EvalOutput, EvalError> {
        let mut loader = DefaultCueLoader::default();
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let load_opts = options.effective_load_options();
        let loaded = loader.load_files(PackageLoaderLoadFilesArgs {
            working_dir: work_dir,
            files,
            options: &load_opts,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        })?;
        self.eval_loaded_with_fs(CueEvaluatorEvalLoadedWithFsArgs {
            loaded: &loaded,
            source_map,
            diags,
            fs: &OsFileSystem,
            options,
        })
    }

    /// Evaluates an explicit list of `.cue` files inside any [`FileSystem`].
    ///
    /// # Errors
    ///
    /// Returns an error if eval files fs fails.
    pub fn eval_files_fs<F: FileSystem>(
        &self,
        CueEvaluatorEvalFilesFsArgs {
            fs,
            work_dir,
            files,
            options,
        }: CueEvaluatorEvalFilesFsArgs<'_, '_, '_, '_, F>,
    ) -> Result<EvalOutput, EvalError> {
        self.eval_files_in_map(CueEvaluatorEvalFilesInMapArgs {
            fs,
            work_dir,
            files,
            options,
            source_map: InMemorySourceMap::new(),
        })
    }

    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn eval_files_in_map<F: FileSystem>(
        &self,
        CueEvaluatorEvalFilesInMapArgs {
            fs,
            work_dir,
            files,
            options,
            mut source_map,
        }: CueEvaluatorEvalFilesInMapArgs<'_, '_, '_, '_, F>,
    ) -> Result<EvalOutput, EvalError> {
        let mut loader = CuePackageLoader::with_offline_fs(fs);
        let mut diags = VecDiagnosticSink::new();
        let load_opts = options.effective_load_options();
        let loaded = loader.load_files(PackageLoaderLoadFilesArgs {
            working_dir: work_dir,
            files,
            options: &load_opts,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        })?;
        let fs_ref = loader.fs();
        self.eval_loaded_with_fs(CueEvaluatorEvalLoadedWithFsArgs {
            loaded: &loaded,
            source_map,
            diags,
            fs: fs_ref,
            options,
        })
    }

    /// Evaluates a standalone inline CUE source string in an isolated [`MemoryFileSystem`].
    ///
    /// # Errors
    ///
    /// Returns an error if eval source fails.
    pub fn eval_source(
        &self,
        source: &str,
        options: &EvalOptions,
    ) -> Result<EvalOutput, EvalError> {
        self.eval_source_with_map(source, options, InMemorySourceMap::new())
    }

    /// Evaluate isolated inline source while preserving file IDs from previous batch items.
    ///
    /// # Errors
    ///
    /// Returns an error if eval source with map fails.
    pub fn eval_source_with_map(
        &self,
        source: &str,
        options: &EvalOptions,
        source_map: InMemorySourceMap,
    ) -> Result<EvalOutput, EvalError> {
        let fs = MemoryFileSystem::new();
        let root = Path::new("/inline");
        fs.add_dir(root);
        // The loader reuses existing IDs by path, even across isolated file systems.
        let mut path = root.join("input.cue");
        let mut index = source_map.files().len();
        while source_map.file_by_path(&path.to_string_lossy()).is_some() {
            path = root.join(format!("input-{index}.cue"));
            index += 1;
        }
        fs.add_file(&path, source.as_bytes());
        self.eval_files_in_map(CueEvaluatorEvalFilesInMapArgs {
            fs,
            work_dir: root,
            files: &[&path],
            options,
            source_map,
        })
    }

    /// Evaluates an already-loaded [`LoadResult`] + [`InMemorySourceMap`].
    ///
    /// # Errors
    ///
    /// Returns an error if eval loaded fails.
    pub fn eval_loaded(
        &self,
        loaded: &LoadResult,
        source_map: InMemorySourceMap,
        options: &EvalOptions,
    ) -> Result<EvalOutput, EvalError> {
        self.eval_loaded_with_fs(CueEvaluatorEvalLoadedWithFsArgs {
            loaded,
            source_map,
            diags: VecDiagnosticSink::new(),
            fs: &OsFileSystem,
            options,
        })
    }

    fn eval_loaded_with_fs<F: FileSystem>(
        &self,
        args: CueEvaluatorEvalLoadedWithFsArgs<'_, '_, '_, F>,
    ) -> Result<EvalOutput, EvalError> {
        let cancel = args.options.cancel.clone();
        if cancel.is_cancelled() {
            return Err(EvalError::Cancelled);
        }
        let out = self.eval_loaded_uncancelled(args)?;
        // A cancelled evaluation produced bottoms for the work it skipped, so its
        // output must never be mistaken for the real result.
        if cancel.is_cancelled() {
            return Err(EvalError::Cancelled);
        }
        Ok(out)
    }

    fn eval_loaded_uncancelled<F: FileSystem>(
        &self,
        CueEvaluatorEvalLoadedWithFsArgs {
            loaded,
            mut source_map,
            mut diags,
            fs,
            options,
        }: CueEvaluatorEvalLoadedWithFsArgs<'_, '_, '_, F>,
    ) -> Result<EvalOutput, EvalError> {
        if loaded.packages.is_empty() || loaded.roots.is_empty() {
            return Err(EvalError::MissingPackage(
                "no CUE packages loaded".to_string(),
            ));
        }

        // Parse every unique FileId once (in parallel for large multi-package loads).
        let mut unique_file_ids = Vec::new();
        let mut seen_file_ids: FxHashSet<FileId> = FxHashSet::default();
        for pkg in &loaded.packages {
            for lf in &pkg.files {
                if seen_file_ids.insert(lf.file_id) {
                    unique_file_ids.push(lf.file_id);
                }
            }
        }
        let mut parsed_files_by_id: FxHashMap<FileId, _> =
            FxHashMap::with_capacity_and_hasher(unique_file_ids.len() + 1, FxBuildHasher);
        if loaded.roots.len() >= PARALLEL_ROOTS_MIN
            && unique_file_ids.len() >= PARALLEL_PARSE_MIN_FILES
        {
            let parsed_batch: Vec<_> = unique_file_ids
                .par_iter()
                .map(|&fid| {
                    let src = source_map.get_file(fid).map_or("", |sf| sf.source());
                    let mut local_diags = VecDiagnosticSink::new();
                    let parsed = parse_file(fid, src, &mut local_diags);
                    (fid, parsed, local_diags.into_diagnostics())
                })
                .collect();
            for (fid, parsed, local_diags) in parsed_batch {
                parsed_files_by_id.insert(fid, parsed);
                for diag in local_diags {
                    diags.emit(diag);
                }
            }
        } else {
            for fid in unique_file_ids {
                let src = source_map.get_file(fid).map_or("", |sf| sf.source());
                parsed_files_by_id.insert(fid, parse_file(fid, src, &mut diags));
            }
        }

        // If `-e` expression is provided, validate & parse synthetic field snippet for primary root.
        let primary_root_idx = loaded.roots[0];
        let expr_file_id = if let Some(ref expr_str) = options.expression {
            // Quick parse check for syntax errors in `-e`
            let check_fid = source_map.add_file("<expr-check>", expr_str.clone());
            let mut expr_diags = VecDiagnosticSink::new();
            let _ = rscue_parser::parse_expr(check_fid, expr_str, &mut expr_diags);
            if let Some(first_err) = expr_diags
                .diagnostics()
                .iter()
                .find(|d| d.severity == rscue_core::Severity::Error)
            {
                return Err(EvalError::ExprPath {
                    path: expr_str.clone(),
                    message: first_err.message.clone(),
                });
            }

            let pkg_header = match &loaded.packages[primary_root_idx].package_name {
                Some(name) => format!("package {name}\n"),
                None => String::new(),
            };
            let synth_src = format!("{pkg_header}{EXPR_SYNTHETIC_FIELD}: ({expr_str})\n");
            let synth_fid = source_map.add_file("<eval-expr>", synth_src.clone());
            let pf = parse_file(synth_fid, &synth_src, &mut diags);
            parsed_files_by_id.insert(synth_fid, pf);
            Some(synth_fid)
        } else {
            None
        };

        // Compile all loaded packages into one shared HirArena with distinct PkgIds
        let mut hir = HirArena::new();
        let mut compiler = CueCompiler::new();
        let mut compiled_pkgs = Vec::with_capacity(loaded.packages.len());

        // Cache module language version checks by module root
        let mut mod_allow_siblings_cache: FxHashMap<PathBuf, bool> = FxHashMap::default();
        let mod_parser = CueModFileParser;

        for (idx, lpkg) in loaded.packages.iter().enumerate() {
            let pkg_id = PkgId::new(u32::try_from(idx).unwrap_or(u32::MAX));
            let mut pfs: Vec<ParsedFile<'_>> = Vec::with_capacity(lpkg.files.len() + 1);
            for lf in &lpkg.files {
                if let Some((ast_file, ast_arena)) = parsed_files_by_id.get(&lf.file_id) {
                    pfs.push(ParsedFile::new(ast_file, ast_arena));
                }
            }
            if idx == primary_root_idx
                && let Some(efid) = expr_file_id
                && let Some((ast_file, ast_arena)) = parsed_files_by_id.get(&efid)
            {
                pfs.push(ParsedFile::new(ast_file, ast_arena));
            }
            let hir_pkg = compiler.compile_package(CompilerCompilePackageArgs {
                files: &pfs,
                pkg_id,
                hir: &mut hir,
                diags: &mut diags,
            });

            let pkg_module_root = lpkg.module_root.as_deref().unwrap_or(lpkg.dir.as_path());
            crate::embed::inject_embeds_in_package(InjectEmbedsInPackageArgs {
                fs,
                module_root: pkg_module_root,
                source_map: &source_map,
                hir: &mut hir,
                hir_pkg,
            })?;

            let allow_siblings =
                determine_allow_embedding_siblings(DetermineAllowEmbeddingSiblingsArgs {
                    module_root: lpkg.module_root.as_deref(),
                    override_ver: options.language_version_override.as_deref(),
                    fs,
                    parser: mod_parser,
                    cache: &mut mod_allow_siblings_cache,
                });
            compiled_pkgs.push((idx, pkg_id, hir_pkg, allow_siblings));
        }
        let mut overlays: Vec<CompiledOverlay> = Vec::with_capacity(options.overlays.len());
        for overlay in &options.overlays {
            let (Some(&target), Some(&scope)) = (
                loaded.roots.get(overlay.root),
                loaded.by_key.get(&overlay.hidden_scope),
            ) else {
                // A package that is not loaded has no hidden fields to set.
                continue;
            };
            let overlay_fid = source_map.add_file("<overlay>", overlay.source.clone());
            let (ast_file, ast_arena) = parse_file(overlay_fid, &overlay.source, &mut diags);
            let scope_pkg_id = PkgId::new(u32::try_from(scope).unwrap_or(u32::MAX));
            let overlay_pkg = compiler.compile_package(CompilerCompilePackageArgs {
                files: &[ParsedFile::new(&ast_file, &ast_arena)],
                pkg_id: scope_pkg_id,
                hir: &mut hir,
                diags: &mut diags,
            });
            overlays.push((target, overlay_pkg, scope_pkg_id));
        }
        if options.skip_teardown {
            std::mem::forget(parsed_files_by_id);
        }

        let total_source_bytes: usize = loaded
            .packages
            .iter()
            .flat_map(|p| &p.files)
            .filter_map(|lf| source_map.get_file(lf.file_id))
            .map(|sf| sf.source().len())
            .sum();

        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(loaded.roots.len())
            .min(PARALLEL_EVAL_MAX_WORKERS);
        if expr_file_id.is_none() && workers > 1 && loaded.roots.len() >= PARALLEL_ROOTS_MIN {
            let all_diags = diags.into_diagnostics();
            let roots = self.eval_roots_parallel(CueEvaluatorEvalRootsParallelArgs {
                loaded,
                hir: &mut hir,
                compiled_pkgs: &compiled_pkgs,
                options,
                all_diags: &all_diags,
                sources: &source_map,
                workers,
                overlays: &overlays,
            })?;
            if options.skip_teardown {
                std::mem::forget(hir);
            }
            let primary_val = roots[0].1.clone();
            return Ok(EvalOutput {
                value: primary_val,
                roots,
                diagnostics: all_diags,
                source_map,
            });
        }

        let run_eval = || -> Result<EvalOutput, EvalError> {
            let mut engine = CueEvalEngine::new(CueEvalEngineNewArgs {
                hir: &mut hir,
                stdlib: self.stdlib,
                tags: options.tags.clone(),
                inject_vars: options.inject_vars,
                promote_float_bounds: options.promote_float_bounds,
            });

            engine.state.sources = Some(&source_map);
            engine.state.cancel = options.cancel.clone();
            register_packages(RegisterPackagesArgs {
                engine: &mut engine,
                stdlib: self.stdlib,
                loaded,
                compiled_pkgs: &compiled_pkgs,
            });
            for &(pkg_idx, overlay, overlay_pkg_id) in &overlays {
                engine.add_root_overlay(CueEvalEngineAddRootOverlayArgs {
                    pkg_idx,
                    overlay,
                    overlay_pkg_id,
                });
            }

            let all_diags: Vec<Diagnostic> = diags.into_diagnostics();

            if expr_file_id.is_some() {
                let root_vid = engine.state.packages[primary_root_idx].root_vertex;
                engine.eval_vertex_inner(root_vid);
                let pkg_id = engine.state.packages[primary_root_idx].pkg_id;
                let expr_lbl = engine.state.hir.interner_mut().intern_label(
                    EXPR_SYNTHETIC_FIELD,
                    LabelKind::Hidden,
                    Some(pkg_id),
                );
                let target_vid = match &engine.state.arena.vertex(root_vid).value {
                    crate::graph::VertexValue::Struct(st) => {
                        st.get_field(expr_lbl).map(|s| s.value)
                    }
                    _ => None,
                };
                let val = if let Some(tv) = target_vid {
                    engine.eval_vertex(tv);
                    engine.materialize_recursive(tv);
                    let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
                    let node = freeze_vertex(FreezeVertexArgs {
                        id: tv,
                        arena: &engine.state.arena,
                        interner: engine.state.hir.interner(),
                        memo: &mut memo,
                    });
                    EvaluatedValue::new(node, all_diags.clone())
                } else {
                    let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
                    let node = freeze_vertex(FreezeVertexArgs {
                        id: root_vid,
                        arena: &engine.state.arena,
                        interner: engine.state.hir.interner(),
                        memo: &mut memo,
                    });
                    EvaluatedValue::new(node, all_diags.clone())
                };
                let key = loaded.packages[primary_root_idx].import_path.clone();
                return Ok(EvalOutput {
                    value: val.clone(),
                    roots: vec![(key, val)],
                    diagnostics: all_diags,
                    source_map,
                });
            }

            let mut roots_out = Vec::with_capacity(loaded.roots.len());
            let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
            for &ridx in &loaded.roots {
                let root_vid = engine.eval_package(ridx);
                if options.track_origins {
                    engine.state.arena.annotate_origins(engine.state.hir);
                }
                let freeze = if options.export_data_only {
                    freeze_vertex_for_export
                } else {
                    freeze_vertex
                };
                let node = freeze(FreezeVertexArgs {
                    id: root_vid,
                    arena: &engine.state.arena,
                    interner: engine.state.hir.interner(),
                    memo: &mut memo,
                });
                let eval_val = EvaluatedValue::new(node, all_diags.clone());
                let key = loaded.packages[ridx].import_path.clone();
                roots_out.push((key, eval_val));
            }

            if options.skip_teardown {
                std::mem::forget(memo);
                std::mem::forget(engine);
            } else {
                drop(engine);
            }
            let primary_val = roots_out[0].1.clone();
            Ok(EvalOutput {
                value: primary_val,
                roots: roots_out,
                diagnostics: all_diags,
                source_map,
            })
        };

        let out = if loaded.packages.len() > 2 || total_source_bytes > 1024 {
            std::thread::scope(|s| {
                std::thread::Builder::new()
                    .name("rscue-evaluator".to_string())
                    .stack_size(EVAL_STACK_SIZE)
                    .spawn_scoped(s, run_eval)
                    .map_err(|e| EvalError::Eval(format!("failed to spawn eval thread: {e}")))?
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
        } else {
            run_eval()
        }?;
        if options.skip_teardown {
            std::mem::forget(hir);
        }
        Ok(out)
    }
}

struct CueEvaluatorEvalRootsParallelArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    loaded: &'a0 LoadResult,
    hir: &'a1 mut HirArena,
    compiled_pkgs: &'a2 [CompiledPkg],
    options: &'a3 EvalOptions,
    all_diags: &'a4 [Diagnostic],
    sources: &'a5 InMemorySourceMap,
    workers: usize,
    overlays: &'a6 [CompiledOverlay],
}

impl CueEvaluator {
    /// Evaluates every root package on `workers` threads. Each worker owns a clone of the
    /// compiled HIR and an independent engine (optionally seeded with pre-evaluated shared
    /// non-root dependencies), pulling roots from a shared queue; results are returned in root order.
    #[allow(clippy::too_many_arguments)]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn eval_roots_parallel(
        &self,
        CueEvaluatorEvalRootsParallelArgs {
            loaded,
            hir,
            compiled_pkgs,
            options,
            all_diags,
            sources,
            workers,
            overlays,
        }: CueEvaluatorEvalRootsParallelArgs<'_, '_, '_, '_, '_, '_, '_>,
    ) -> Result<Vec<(String, EvaluatedValue)>, EvalError> {
        let n = loaded.roots.len();
        let next = AtomicUsize::new(0);
        let results: Mutex<Vec<Option<(String, EvaluatedValue)>>> = Mutex::new(vec![None; n]);

        let freeze = if options.export_data_only {
            freeze_vertex_for_export
        } else {
            freeze_vertex
        };
        let import_targets_by_pkg = build_import_targets(self.stdlib, loaded, compiled_pkgs);
        let base_snapshot = preevaluate_shared_deps(PreevaluateSharedDepsArgs {
            stdlib: self.stdlib,
            loaded,
            hir,
            compiled_pkgs,
            import_targets_by_pkg: &import_targets_by_pkg,
            sources,
            options,
        })?;
        let shared_hir: &HirArena = &*hir;
        let worker = || {
            let mut local_hir = shared_hir.clone();
            let mut engine = if let Some(ref snap) = base_snapshot {
                CueEvalEngine::from_snapshot(CueEvalEngineFromSnapshotArgs {
                    hir: &mut local_hir,
                    stdlib: self.stdlib,
                    snapshot: snap,
                    tags: options.tags.clone(),
                    inject_vars: options.inject_vars,
                    promote_float_bounds: options.promote_float_bounds,
                })
            } else {
                let mut e = CueEvalEngine::new(CueEvalEngineNewArgs {
                    hir: &mut local_hir,
                    stdlib: self.stdlib,
                    tags: options.tags.clone(),
                    inject_vars: options.inject_vars,
                    promote_float_bounds: options.promote_float_bounds,
                });
                register_packages_with_targets(RegisterPackagesWithTargetsArgs {
                    engine: &mut e,
                    loaded,
                    compiled_pkgs,
                    import_targets_by_pkg: &import_targets_by_pkg,
                });
                e
            };
            engine.state.sources = Some(sources);
            engine.state.cancel = options.cancel.clone();
            for &(pkg_idx, overlay, overlay_pkg_id) in overlays {
                engine.add_root_overlay(CueEvalEngineAddRootOverlayArgs {
                    pkg_idx,
                    overlay,
                    overlay_pkg_id,
                });
            }
            let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let ridx = loaded.roots[i];
                let root_vid = engine.eval_package(ridx);
                if options.track_origins {
                    engine.state.arena.annotate_origins(engine.state.hir);
                }
                let node = freeze(FreezeVertexArgs {
                    id: root_vid,
                    arena: &engine.state.arena,
                    interner: engine.state.hir.interner(),
                    memo: &mut memo,
                });
                let item = (
                    loaded.packages[ridx].import_path.clone(),
                    EvaluatedValue::new(node, all_diags.to_vec()),
                );
                results.lock().unwrap_or_else(PoisonError::into_inner)[i] = Some(item);
            }
            if options.skip_teardown {
                std::mem::forget(memo);
                std::mem::forget(engine);
                std::mem::forget(local_hir);
            }
        };

        std::thread::scope(|s| -> Result<(), EvalError> {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let handle = std::thread::Builder::new()
                    .name("rscue-evaluator".to_string())
                    .stack_size(EVAL_STACK_SIZE)
                    .spawn_scoped(s, worker)
                    .map_err(|e| EvalError::Eval(format!("failed to spawn eval thread: {e}")))?;
                handles.push(handle);
            }
            for handle in handles {
                handle
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
            }
            Ok(())
        })?;

        Ok(results
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|item| item.expect("every root evaluated by a worker"))
            .collect())
    }
}

/// Pre-computes resolved package/stdlib import targets once per compiled package.
fn build_import_targets(
    stdlib: &DefaultStdlibRegistry,
    loaded: &LoadResult,
    compiled_pkgs: &[CompiledPkg],
) -> Vec<FxHashMap<String, ResolvedImportEntry>> {
    compiled_pkgs
        .iter()
        .map(|&(idx, _, _, _)| {
            let lpkg = &loaded.packages[idx];
            let mut import_targets = FxHashMap::default();
            for (raw, canonical) in &lpkg.resolved_import_map {
                if let Some(&target_idx) = loaded.by_key.get(canonical) {
                    import_targets.insert(raw.clone(), ResolvedImportEntry::Package(target_idx));
                } else if stdlib.has_package(canonical) {
                    import_targets
                        .insert(raw.clone(), ResolvedImportEntry::Stdlib(canonical.clone()));
                }
            }
            for stdlib_path in &lpkg.stdlib_imports {
                import_targets
                    .entry(stdlib_path.clone())
                    .or_insert_with(|| ResolvedImportEntry::Stdlib(stdlib_path.clone()));
            }
            import_targets
        })
        .collect()
}

struct PreevaluateSharedDepsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    stdlib: &'a0 DefaultStdlibRegistry,
    loaded: &'a1 LoadResult,
    hir: &'a2 mut HirArena,
    compiled_pkgs: &'a3 [CompiledPkg],
    import_targets_by_pkg: &'a4 [FxHashMap<String, ResolvedImportEntry>],
    sources: &'a5 InMemorySourceMap,
    options: &'a6 EvalOptions,
}

/// Evaluates non-root dependency packages referenced by 2+ roots once on a base engine and
/// captures a quiescent snapshot for parallel worker engines.
fn preevaluate_shared_deps(
    PreevaluateSharedDepsArgs {
        stdlib,
        loaded,
        hir,
        compiled_pkgs,
        import_targets_by_pkg,
        sources,
        options,
    }: PreevaluateSharedDepsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<Option<EngineSnapshot>, EvalError> {
    let root_set: FxHashSet<usize> = loaded.roots.iter().copied().collect();
    let mut dep_ref_counts = vec![0usize; loaded.packages.len()];
    for &ridx in &loaded.roots {
        let mut seen: FxHashSet<usize> = FxHashSet::default();
        let mut stack = vec![ridx];
        seen.insert(ridx);
        while let Some(cur) = stack.pop() {
            for entry in import_targets_by_pkg[cur].values() {
                if let ResolvedImportEntry::Package(target_idx) = *entry
                    && seen.insert(target_idx)
                {
                    if !root_set.contains(&target_idx) {
                        dep_ref_counts[target_idx] += 1;
                    }
                    stack.push(target_idx);
                }
            }
        }
    }
    let shared_deps: Vec<usize> = (0..loaded.packages.len())
        .filter(|&i| dep_ref_counts[i] >= 2)
        .collect();
    if shared_deps.is_empty() {
        return Ok(None);
    }

    let mut imported_def_labels: FxHashSet<LabelId> = FxHashSet::default();
    for raw_idx in 0..hir.expr_count() {
        if let HirExpr::Selector { base, label, .. } = *hir.expr(HirExprId::from_raw(
            u32::try_from(raw_idx).unwrap_or(u32::MAX),
        )) && label.is_definition()
            && matches!(
                hir.expr(base),
                HirExpr::Ref {
                    reference: ResolvedRef::Import { .. },
                    ..
                }
            )
        {
            imported_def_labels.insert(label);
        }
    }

    let snapshot = std::thread::scope(|s| -> Result<EngineSnapshot, EvalError> {
        let handle = std::thread::Builder::new()
            .name("rscue-pre-eval".to_string())
            .stack_size(EVAL_STACK_SIZE)
            .spawn_scoped(s, || {
                let mut base_engine = CueEvalEngine::new(CueEvalEngineNewArgs {
                    hir,
                    stdlib,
                    tags: options.tags.clone(),
                    inject_vars: options.inject_vars,
                    promote_float_bounds: options.promote_float_bounds,
                });
                base_engine.state.sources = Some(sources);
                base_engine.state.cancel = options.cancel.clone();
                register_packages_with_targets(RegisterPackagesWithTargetsArgs {
                    engine: &mut base_engine,
                    loaded,
                    compiled_pkgs,
                    import_targets_by_pkg,
                });
                for &dep_idx in &shared_deps {
                    let dep_root_vid = base_engine.state.packages[dep_idx].root_vertex;
                    base_engine.eval_vertex_inner(dep_root_vid);
                    if !imported_def_labels.is_empty()
                        && let VertexValue::Struct(ref st) =
                            base_engine.state.arena.vertex(dep_root_vid).value
                    {
                        let def_vids: Vec<_> = st
                            .fields
                            .iter()
                            .filter(|slot| {
                                slot.label.is_definition()
                                    && imported_def_labels.contains(&slot.label)
                            })
                            .map(|slot| slot.value)
                            .collect();
                        for val_vid in def_vids {
                            base_engine.eval_vertex_inner(val_vid);
                        }
                    }
                }
                base_engine.snapshot()
            })
            .map_err(|e| EvalError::Eval(format!("failed to spawn pre-eval thread: {e}")))?;
        Ok(handle
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    })?;
    Ok(Some(snapshot))
}

struct RegisterPackagesWithTargetsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    engine: &'a0 mut CueEvalEngine<'a1, DefaultStdlibRegistry>,
    loaded: &'a2 LoadResult,
    compiled_pkgs: &'a3 [CompiledPkg],
    import_targets_by_pkg: &'a4 [FxHashMap<String, ResolvedImportEntry>],
}

/// Registers every compiled package (with pre-computed import targets) in `engine`.
fn register_packages_with_targets(
    RegisterPackagesWithTargetsArgs {
        engine,
        loaded,
        compiled_pkgs,
        import_targets_by_pkg,
    }: RegisterPackagesWithTargetsArgs<'_, '_, '_, '_, '_>,
) {
    for (&(idx, pkg_id, hir_pkg, allow_siblings), targets) in
        compiled_pkgs.iter().zip(import_targets_by_pkg)
    {
        engine.register_package(CueEvalEngineRegisterPackageArgs {
            canonical_key: loaded.packages[idx].import_path.clone(),
            pkg_id,
            hir_pkg,
            allow_embedding_siblings: allow_siblings,
            import_targets: targets.clone(),
        });
    }
}

struct RegisterPackagesArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    engine: &'a0 mut CueEvalEngine<'a1, DefaultStdlibRegistry>,
    stdlib: &'a2 DefaultStdlibRegistry,
    loaded: &'a3 LoadResult,
    compiled_pkgs: &'a4 [CompiledPkg],
}

/// Registers every compiled package (with resolved package/stdlib imports) in `engine`.
fn register_packages(
    RegisterPackagesArgs {
        engine,
        stdlib,
        loaded,
        compiled_pkgs,
    }: RegisterPackagesArgs<'_, '_, '_, '_, '_>,
) {
    let targets = build_import_targets(stdlib, loaded, compiled_pkgs);
    register_packages_with_targets(RegisterPackagesWithTargetsArgs {
        engine,
        loaded,
        compiled_pkgs,
        import_targets_by_pkg: &targets,
    });
}

/// Session-oriented alias for [`CueEvaluator`] with bound default [`EvalOptions`].
#[derive(Debug, Default)]
pub struct EvalSession {
    evaluator: CueEvaluator,
    options: EvalOptions,
}

impl EvalSession {
    #[must_use]
    /// Creates a new instance.
    pub fn new(options: EvalOptions) -> Self {
        Self {
            evaluator: CueEvaluator::new(),
            options,
        }
    }

    /// Evaluates dir.
    ///
    /// # Errors
    ///
    /// Returns an error if eval dir fails.
    pub fn eval_dir(&self, work_dir: &Path, targets: &[&str]) -> Result<EvalOutput, EvalError> {
        self.evaluator.eval_dir(work_dir, targets, &self.options)
    }

    /// Evaluates fs.
    ///
    /// # Errors
    ///
    /// Returns an error if eval fs fails.
    pub fn eval_fs<F: FileSystem>(
        &self,
        fs: F,
        work_dir: &Path,
        targets: &[&str],
    ) -> Result<EvalOutput, EvalError> {
        self.evaluator.eval_fs(CueEvaluatorEvalFsArgs {
            fs,
            work_dir,
            targets,
            options: &self.options,
        })
    }

    /// Evaluates source.
    ///
    /// # Errors
    ///
    /// Returns an error if eval source fails.
    pub fn eval_source(&self, source: &str) -> Result<EvalOutput, EvalError> {
        self.evaluator.eval_source(source, &self.options)
    }

    /// Evaluates files.
    ///
    /// # Errors
    ///
    /// Returns an error if eval files fails.
    pub fn eval_files(&self, work_dir: &Path, files: &[&Path]) -> Result<EvalOutput, EvalError> {
        self.evaluator.eval_files(work_dir, files, &self.options)
    }
}

struct DetermineAllowEmbeddingSiblingsArgs<'a0, 'a1, 'a2, 'a3, F: FileSystem> {
    module_root: Option<&'a0 Path>,
    override_ver: Option<&'a1 str>,
    fs: &'a2 F,
    parser: CueModFileParser,
    cache: &'a3 mut FxHashMap<PathBuf, bool>,
}

fn determine_allow_embedding_siblings<F: FileSystem>(
    DetermineAllowEmbeddingSiblingsArgs {
        module_root,
        override_ver,
        fs,
        parser,
        cache,
    }: DetermineAllowEmbeddingSiblingsArgs<'_, '_, '_, '_, F>,
) -> bool {
    if let Some(v) = override_ver {
        return version_allows_embedding_siblings(v);
    }
    let Some(root) = module_root else {
        // Standalone CUE without cue.mod/module.cue: spec embedding bypass enabled.
        return true;
    };
    if let Some(&cached) = cache.get(root) {
        return cached;
    }
    let mod_cue_path = root.join("cue.mod").join("module.cue");
    let allow = match fs.read_source(&mod_cue_path) {
        Ok(text) => match parser.parse_mod_file(&mod_cue_path, &text) {
            Ok(mf) => mf
                .language
                .as_ref()
                .is_none_or(|lang| version_allows_embedding_siblings(&lang.version)),
            Err(_) => true,
        },
        Err(_) => true,
    };
    cache.insert(root.to_path_buf(), allow);
    allow
}

fn version_allows_embedding_siblings(ver: &str) -> bool {
    let trimmed = ver.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    major == 0 && minor < 18
}
