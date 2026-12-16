//! Input target resolution, JSON/YAML data ingestion, schema evaluation, and multi-root batching.

use rscue_export::options::{Braces, Show, TrailingNewline};
use rscue_loader::loader::PackageLoaderLoadArgsArgs;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rscue_core::{
    Diagnostic, FileSystem, InMemorySourceMap, MaterializedValue, OsFileSystem, Severity,
    SourceMap, VecDiagnosticSink, rawarg,
};
use rscue_evaluator::{CueEvaluator, EvalOptions, EvalOutput, EvaluatedValue};
use rscue_loader::module::parse_import_path;
use rscue_loader::{
    CuePackageLoader, DefaultCueLoader, LoadResult, LoadedFile, LoadedPackage, PackageLoader,
    ScannedFileHeader,
};
use rscue_stdlib::json_fmt::{unmarshal_json, unmarshal_json_stream};
use rscue_stdlib::yaml::parse_yaml_documents;

use crate::error::CliError;
use crate::traits::CliContext;

/// Callback receiving each evaluated document.
type ValueVisitor<'a> = &'a mut dyn FnMut(&EvaluatedValue);

/// Non-CUE data file formats supported alongside CUE packages/files.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DataFormat {
    /// The json variant.
    Json,
    /// The json lines variant.
    JsonLines,
    /// The yaml variant.
    Yaml,
}

/// A non-CUE data input file discovered from CLI positional arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataFileSpec {
    /// The path.
    pub path: PathBuf,
    /// The format.
    pub format: DataFormat,
}

/// Parsed single data document produced from a JSON, JSONL, or YAML input file.
#[derive(Clone, Debug)]
pub struct DataDocument {
    /// The path.
    pub path: PathBuf,
    /// The doc index.
    pub doc_index: usize,
    /// The value.
    pub value: MaterializedValue,
}

impl DataDocument {
    #[must_use]
    /// Returns the display name.
    pub fn display_name(&self) -> String {
        if self.doc_index == 0 {
            rawarg::decode(self.path.as_os_str()).into_owned()
        } else {
            format!(
                "{}#{}",
                rawarg::decode(self.path.as_os_str()),
                self.doc_index + 1
            )
        }
    }
}

/// Partitioned CLI positional inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassifiedInputs {
    /// The cue targets.
    pub cue_targets: Vec<String>,
    /// The data files.
    pub data_files: Vec<DataFileSpec>,
}

/// Output of loading & evaluating one or more CUE targets / expressions / data documents.
#[derive(Debug)]
pub struct EvalBatch {
    /// Each entry is `(label_or_import_path, evaluated_value)`.
    pub items: Vec<(String, EvaluatedValue)>,
    /// Diagnostics collected during loading, parsing, lowering, and evaluation.
    pub diagnostics: Vec<Diagnostic>,
    /// Source map covering all loaded `.cue` and synthesized data files.
    pub source_map: InMemorySourceMap,
}

/// Execution configuration for target resolution and evaluation.
#[derive(Clone, Debug)]
pub struct EvalRequest<'a> {
    /// The inputs.
    pub inputs: &'a [String],
    /// The eval options.
    pub eval_options: &'a EvalOptions,
    /// The expressions.
    pub expressions: &'a [String],
    /// The schemas.
    pub schemas: &'a [String],
    /// When `true` (`vet`), each non-CUE document is validated independently instead of merging.
    pub independent_data_docs: bool,
    /// When `true` (`vet`), reject data files passed without a `.cue` file or `-d` schema.
    pub require_schema_for_data: bool,
}

/// Classifies CLI positional args into CUE targets vs non-CUE JSON/YAML data files.
///
/// Defaults to `["."]` when `inputs` is empty.
pub fn classify_inputs<F: FileSystem>(
    work_dir: &Path,
    inputs: &[String],
    fs: &F,
) -> ClassifiedInputs {
    if inputs.is_empty() {
        return ClassifiedInputs {
            cue_targets: vec![".".to_string()],
            data_files: Vec::new(),
        };
    }

    let mut out = ClassifiedInputs::default();
    for raw in inputs {
        if let Some(spec) = detect_data_file(work_dir, raw, fs) {
            out.data_files.push(spec);
        } else {
            out.cue_targets.push(raw.clone());
        }
    }
    out
}

fn detect_data_file<F: FileSystem>(work_dir: &Path, raw: &str, fs: &F) -> Option<DataFileSpec> {
    if let Some(rest) = raw.strip_prefix("json:") {
        return Some(DataFileSpec {
            path: rawarg::path(rest).into_owned(),
            format: DataFormat::Json,
        });
    }
    if let Some(rest) = raw
        .strip_prefix("jsonl:")
        .or_else(|| raw.strip_prefix("ndjson:"))
    {
        return Some(DataFileSpec {
            path: rawarg::path(rest).into_owned(),
            format: DataFormat::JsonLines,
        });
    }
    if let Some(rest) = raw
        .strip_prefix("yaml:")
        .or_else(|| raw.strip_prefix("yml:"))
    {
        return Some(DataFileSpec {
            path: rawarg::path(rest).into_owned(),
            format: DataFormat::Yaml,
        });
    }

    if raw.contains("...") || raw.contains(':') || raw.ends_with('/') || raw.ends_with('\\') {
        return None;
    }
    if parse_import_path(raw).has_target_version() {
        return None;
    }

    let p = rawarg::path(raw);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        work_dir.join(&p)
    };
    if fs.is_dir(&resolved) {
        return None;
    }

    let ext = p.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("json") {
        Some(DataFileSpec {
            path: p.to_path_buf(),
            format: DataFormat::Json,
        })
    } else if ext.eq_ignore_ascii_case("jsonl") || ext.eq_ignore_ascii_case("ndjson") {
        Some(DataFileSpec {
            path: p.to_path_buf(),
            format: DataFormat::JsonLines,
        })
    } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
        Some(DataFileSpec {
            path: p.to_path_buf(),
            format: DataFormat::Yaml,
        })
    } else {
        None
    }
}

/// Parses a JSON, JSONL, or YAML data file into one or more [`DataDocument`] values.
///
/// # Errors
///
/// Returns an error if parse data file fails.
pub fn parse_data_file<F: FileSystem>(
    work_dir: &Path,
    spec: &DataFileSpec,
    fs: &F,
) -> Result<Vec<DataDocument>, CliError> {
    let resolved = if spec.path.is_absolute() {
        spec.path.clone()
    } else {
        work_dir.join(&spec.path)
    };
    let source = fs.read_source(&resolved).map_err(|e| CliError::DataParse {
        path: spec.path.clone(),
        message: e.to_string(),
    })?;
    let bytes = source.as_bytes();

    match spec.format {
        DataFormat::Json => {
            let val = unmarshal_json(bytes).map_err(|e| CliError::DataParse {
                path: spec.path.clone(),
                message: e.to_string(),
            })?;
            Ok(vec![DataDocument {
                path: spec.path.clone(),
                doc_index: 0,
                value: val,
            }])
        }
        DataFormat::JsonLines => {
            let val = unmarshal_json_stream(bytes).map_err(|e| CliError::DataParse {
                path: spec.path.clone(),
                message: e.to_string(),
            })?;
            match val {
                MaterializedValue::List(list) => Ok(list
                    .elements
                    .into_iter()
                    .enumerate()
                    .map(|(doc_index, value)| DataDocument {
                        path: spec.path.clone(),
                        doc_index,
                        value,
                    })
                    .collect()),
                other => Ok(vec![DataDocument {
                    path: spec.path.clone(),
                    doc_index: 0,
                    value: other,
                }]),
            }
        }
        DataFormat::Yaml => {
            let docs = parse_yaml_documents(bytes).map_err(|e| CliError::DataParse {
                path: spec.path.clone(),
                message: e.to_string(),
            })?;
            Ok(docs
                .into_iter()
                .enumerate()
                .map(|(doc_index, value)| DataDocument {
                    path: spec.path.clone(),
                    doc_index,
                    value,
                })
                .collect())
        }
    }
}

/// Converts a [`MaterializedValue`] into a standalone CUE source file string.
#[must_use]
pub fn materialized_to_cue_file(val: &MaterializedValue, package_name: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(pkg) = package_name
        && !pkg.is_empty()
    {
        let _ = writeln!(out, "package {pkg}");
    }
    match val {
        MaterializedValue::Struct(st) if !st.fields.is_empty() => {
            for (label, (_, child)) in &st.fields {
                write_cue_label_name(label, &mut out);
                out.push_str(": ");
                write_cue_expr(child, 0, &mut out);
                out.push('\n');
            }
        }
        _ => {
            write_cue_expr(val, 0, &mut out);
            out.push('\n');
        }
    }
    out
}

/// Converts a [`MaterializedValue`] into a CUE expression string (structs keep `{ ... }`).
#[must_use]
pub fn materialized_to_cue_expr(val: &MaterializedValue) -> String {
    let mut out = String::new();
    write_cue_expr(val, 0, &mut out);
    out
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn write_cue_expr(val: &MaterializedValue, indent: usize, out: &mut String) {
    match val {
        MaterializedValue::Top => out.push('_'),
        MaterializedValue::Null => out.push_str("null"),
        MaterializedValue::Bool(Some(true)) => out.push_str("true"),
        MaterializedValue::Bool(Some(false)) => out.push_str("false"),
        MaterializedValue::Int(Some(i)) => {
            let _ = write!(out, "{i}");
        }
        MaterializedValue::Float(Some(f)) => {
            let s = f.as_bigdecimal().to_string();
            out.push_str(&s);
            if !s.contains(['.', 'e', 'E']) {
                out.push_str(".0");
            }
        }
        MaterializedValue::String(Some(s)) => write_cue_quoted_string(s, out),
        MaterializedValue::Bytes(Some(bytes)) => write_cue_bytes_literal(bytes, out),
        MaterializedValue::List(list) => {
            out.push('[');
            for (idx, elem) in list.elements.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_cue_expr(elem, indent, out);
            }
            out.push(']');
        }
        MaterializedValue::Struct(st) => {
            if st.fields.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            let child_indent = indent + 4;
            for (label, (_, child)) in &st.fields {
                for _ in 0..child_indent {
                    out.push(' ');
                }
                write_cue_label_name(label, out);
                out.push_str(": ");
                write_cue_expr(child, child_indent, out);
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
        _ => out.push('_'),
    }
}

fn write_cue_label_name(label: &str, out: &mut String) {
    if is_safe_cue_regular_ident(label) {
        out.push_str(label);
    } else {
        write_cue_quoted_string(label, out);
    }
}

fn is_safe_cue_regular_ident(s: &str) -> bool {
    if matches!(
        s,
        "package"
            | "import"
            | "if"
            | "for"
            | "in"
            | "let"
            | "try"
            | "else"
            | "otherwise"
            | "fallback"
            | "true"
            | "false"
            | "null"
            | "bool"
            | "int"
            | "float"
            | "number"
            | "string"
            | "bytes"
            | "div"
            | "mod"
            | "quo"
            | "rem"
            | "and"
            | "or"
            | "_"
    ) {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn write_cue_quoted_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if c.is_control()
                || matches!(c, '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{007f}') =>
            {
                let code = c as u32;
                if code <= 0xffff {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let _ = write!(out, "\\U{code:08x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_cue_bytes_literal(bytes: &[u8], out: &mut String) {
    out.push('\'');
    for &b in bytes {
        match b {
            b'\'' => out.push_str("\\'"),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            other => {
                let _ = write!(out, "\\x{other:02x}");
            }
        }
    }
    out.push('\'');
}

/// Evaluates CLI inputs using [`DefaultCueLoader`] on the OS filesystem.
///
/// # Errors
///
/// Returns an error if execute eval request fails.
pub fn execute_eval_request(
    ctx: &mut CliContext<'_>,
    req: &EvalRequest<'_>,
) -> Result<EvalBatch, CliError> {
    let evaluator = CueEvaluator::new();
    execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
        ctx,
        fs: &OsFileSystem,
        evaluator: &evaluator,
        req,
    })
}

/// Arguments for [`execute_eval_request_with_fs`].
pub struct ExecuteEvalRequestWithFsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, F: FileSystem + 'static> {
    /// The `ctx` argument.
    pub ctx: &'a0 mut CliContext<'a1>,
    /// The `fs` argument.
    pub fs: &'a2 F,
    /// The `evaluator` argument.
    pub evaluator: &'a3 CueEvaluator,
    /// The `req` argument.
    pub req: &'a4 EvalRequest<'a5>,
}

/// Evaluates CLI inputs over an arbitrary [`FileSystem`] (useful for `MemoryFileSystem` unit tests).
///
/// # Errors
///
/// Returns an error if execute eval request with fs fails.
pub fn execute_eval_request_with_fs<F: FileSystem + 'static>(
    ExecuteEvalRequestWithFsArgs {
        ctx,
        fs,
        evaluator,
        req,
    }: ExecuteEvalRequestWithFsArgs<'_, '_, '_, '_, '_, '_, F>,
) -> Result<EvalBatch, CliError> {
    evaluate_inputs(EvaluateInputsArgs {
        ctx,
        fs,
        evaluator,
        req,
        visit: None,
    })
}

/// Consume independent document values immediately. CUE-only roots stay in the batch.
pub(crate) fn evaluate_for_vet(
    ctx: &mut CliContext<'_>,
    req: &EvalRequest<'_>,
    visit: &mut dyn FnMut(&EvaluatedValue),
) -> Result<EvalBatch, CliError> {
    evaluate_inputs(EvaluateInputsArgs {
        ctx,
        fs: &OsFileSystem,
        evaluator: &CueEvaluator::new(),
        req,
        visit: Some(visit),
    })
}

struct EvaluateInputsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, F: FileSystem + 'static> {
    ctx: &'a0 mut CliContext<'a1>,
    fs: &'a2 F,
    evaluator: &'a3 CueEvaluator,
    req: &'a4 EvalRequest<'a5>,
    visit: Option<ValueVisitor<'a6>>,
}

fn evaluate_inputs<F: FileSystem + 'static>(
    EvaluateInputsArgs {
        ctx,
        fs,
        evaluator,
        req,
        mut visit,
    }: EvaluateInputsArgs<'_, '_, '_, '_, '_, '_, '_, F>,
) -> Result<EvalBatch, CliError> {
    // The CUE lexer takes UTF-8. Report the first invalid byte before passing
    // flags to it, even if that byte is inside a string literal or comment.
    for (flag, args) in [("--expression", req.expressions), ("--schema", req.schemas)] {
        for arg in args {
            if let Some(offset) = rawarg::first_escaped_byte(arg) {
                let prefix = &arg[..offset];
                let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
                let column = prefix.rsplit('\n').next().unwrap_or("").len() + 1;
                return Err(CliError::Plain(format!(
                    "illegal UTF-8 encoding:\n    {flag}:{line}:{column}"
                )));
            }
        }
    }
    let classified = classify_inputs(&ctx.work_dir, req.inputs, fs);

    let mut data_docs = Vec::new();
    for spec in &classified.data_files {
        let docs = parse_data_file(&ctx.work_dir, spec, fs)?;
        data_docs.extend(docs);
    }

    if !req.schemas.is_empty() && data_docs.is_empty() {
        return Err(CliError::Usage(
            "-d/--schema flag requires non-CUE input files".to_string(),
        ));
    }
    if req.require_schema_for_data
        && !data_docs.is_empty()
        && classified.cue_targets.is_empty()
        && req.schemas.is_empty()
    {
        return Err(CliError::Usage(
            "data files specified without a schema".to_string(),
        ));
    }

    let mut source_map = InMemorySourceMap::new();
    let mut loader_diags = VecDiagnosticSink::new();
    let base_loaded = load_cue_targets_with_fs(LoadCueTargetsWithFsArgs {
        fs,
        work_dir: &ctx.work_dir,
        targets: &classified.cue_targets,
        eval_options: req.eval_options,
        source_map: &mut source_map,
        diags: &mut loader_diags,
    })
    .map_err(|err| {
        if err.is_plain() {
            return CliError::Plain(err.to_string());
        }
        let mut diags = loader_diags.take();
        if diags.is_empty() {
            diags.push(err.to_diagnostic());
        }
        let count = diags.len();
        let _ = ctx.emit_diagnostics(&diags, &source_map);
        CliError::Reported { count }
    })?;

    // Skipping drops is only safe for a single evaluation at process exit.
    let mut options = req.eval_options.clone();
    if req.expressions.len() * base_loaded.roots.len() > 1
        || (data_docs.len() > 1 && (req.independent_data_docs || !req.schemas.is_empty()))
        || (!req.schemas.is_empty() && !req.expressions.is_empty())
    {
        options.skip_teardown = false;
    }

    if data_docs.is_empty() {
        return eval_loaded_cue_only(EvalLoadedCueOnlyArgs {
            ctx,
            evaluator,
            loaded: &base_loaded,
            source_map,
            base_diags: loader_diags.into_diagnostics(),
            eval_options: &options,
            expressions: req.expressions,
        });
    }

    // Like Go CUE, reject ambiguous data targets before selecting a primary root.
    if base_loaded.roots.len() > 1 {
        return Err(CliError::Usage(
            "cannot combine data files with multiple packages; select a single package".into(),
        ));
    }

    if !req.schemas.is_empty() {
        return eval_data_against_schemas(EvalDataAgainstSchemasArgs {
            ctx,
            evaluator,
            base_loaded: &base_loaded,
            source_map,
            all_diags: loader_diags.into_diagnostics(),
            eval_options: &options,
            schemas: req.schemas,
            expressions: req.expressions,
            data_docs,
            visit,
        });
    }

    // No `-d`: unify data docs into the primary root package.
    let primary_idx = base_loaded
        .roots
        .first()
        .copied()
        .ok_or_else(|| CliError::Usage("no CUE package root loaded".to_string()))?;
    let pkg_name = base_loaded.packages[primary_idx]
        .package_name
        .clone()
        .or_else(|| options.package_name.clone())
        .filter(|name| !rawarg::has_escaped_bytes(name));

    if req.independent_data_docs {
        let mut all_items = Vec::new();
        let mut all_diags = loader_diags.into_diagnostics();
        let mut batch_map = source_map;

        let mut doc_loaded = base_loaded;
        for doc in data_docs {
            inject_data_doc(InjectDataDocArgs {
                loaded: &mut doc_loaded,
                pkg_idx: primary_idx,
                source_map: &mut batch_map,
                doc: &doc,
                pkg_name: pkg_name.as_deref(),
            });

            let out = run_eval_loaded(RunEvalLoadedArgs {
                ctx,
                evaluator,
                loaded: &doc_loaded,
                source_map: batch_map,
                options: &options,
            })?;
            merge_diags(&mut all_diags, out.diagnostics);
            batch_map = out.source_map;
            // Only the injected file changes between independent evaluations.
            doc_loaded.packages[primary_idx].files.pop();
            if let Some(consume) = &mut visit {
                consume(&out.value);
            } else {
                all_items.push((doc.display_name(), out.value));
            }
        }

        return Ok(EvalBatch {
            items: all_items,
            diagnostics: all_diags,
            source_map: batch_map,
        });
    }

    // Merge all data documents into the primary root package.
    let mut merged_loaded = base_loaded;
    for doc in &data_docs {
        inject_data_doc(InjectDataDocArgs {
            loaded: &mut merged_loaded,
            pkg_idx: primary_idx,
            source_map: &mut source_map,
            doc,
            pkg_name: pkg_name.as_deref(),
        });
    }

    eval_loaded_cue_only(EvalLoadedCueOnlyArgs {
        ctx,
        evaluator,
        loaded: &merged_loaded,
        source_map,
        base_diags: loader_diags.into_diagnostics(),
        eval_options: &options,
        expressions: req.expressions,
    })
}

struct LoadCueTargetsWithFsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, F: FileSystem + 'static> {
    fs: &'a0 F,
    work_dir: &'a1 Path,
    targets: &'a2 [String],
    eval_options: &'a3 EvalOptions,
    source_map: &'a4 mut InMemorySourceMap,
    diags: &'a5 mut VecDiagnosticSink,
}

fn load_cue_targets_with_fs<F: FileSystem + 'static>(
    LoadCueTargetsWithFsArgs {
        fs,
        work_dir,
        targets,
        eval_options,
        source_map,
        diags,
    }: LoadCueTargetsWithFsArgs<'_, '_, '_, '_, '_, '_, F>,
) -> Result<LoadResult, rscue_loader::LoaderError> {
    let os_fs = std::any::TypeId::of::<F>() == std::any::TypeId::of::<OsFileSystem>();
    if targets.is_empty() {
        if os_fs {
            DefaultCueLoader::default().validate_working_module(work_dir)?;
        } else {
            CuePackageLoader::with_offline_fs(fs).validate_working_module(work_dir)?;
        }
        let package = eval_options
            .package_name
            .as_ref()
            .filter(|name| !rawarg::has_escaped_bytes(name))
            .cloned();
        return Ok(make_empty_loaded_result(package));
    }

    let mut load_opts = eval_options.load_options.clone();
    load_opts.build.include_tests |= eval_options.include_tests;
    load_opts.build.include_tools |= eval_options.include_tools;
    for t in &eval_options.tags {
        match t {
            rscue_evaluator::TagBinding::KeyValue { key, value } => {
                load_opts.build.tags.push(format!("{key}={value}"));
            }
            rscue_evaluator::TagBinding::Flag { key } => {
                load_opts.build.tags.push(key.clone());
            }
        }
    }

    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    // Use `DefaultCueLoader` (with OCI registry support) when `OsFileSystem` is used,
    // or offline VFS loader when testing against `MemoryFileSystem`.
    if os_fs {
        let mut loader = DefaultCueLoader::default();
        loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &refs,
            options: &load_opts,
            source_map,
            diagnostics: diags,
        })
    } else {
        let mut loader = CuePackageLoader::with_offline_fs(fs);
        loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &refs,
            options: &load_opts,
            source_map,
            diagnostics: diags,
        })
    }
}

fn make_empty_loaded_result(package_name: Option<String>) -> LoadResult {
    let mut by_key = std::collections::BTreeMap::new();
    let key = "command-line-arguments".to_string();
    by_key.insert(key.clone(), 0);
    LoadResult {
        roots: vec![0],
        packages: vec![LoadedPackage {
            import_path: key,
            package_name,
            dir: PathBuf::from("."),
            module_root: None,
            module_path: None,
            module_version: None,
            files: Vec::new(),
            ignored_files: Vec::new(),
            orphaned_files: Vec::new(),
            stdlib_imports: Vec::new(),
            package_imports: Vec::new(),
            resolved_import_map: std::collections::BTreeMap::new(),
        }],
        by_key,
    }
}

struct InjectDataDocArgs<'a0, 'a1, 'a2, 'a3> {
    loaded: &'a0 mut LoadResult,
    pkg_idx: usize,
    source_map: &'a1 mut InMemorySourceMap,
    doc: &'a2 DataDocument,
    pkg_name: Option<&'a3 str>,
}

fn inject_data_doc(
    InjectDataDocArgs {
        loaded,
        pkg_idx,
        source_map,
        doc,
        pkg_name,
    }: InjectDataDocArgs<'_, '_, '_, '_>,
) {
    let cue_src = materialized_to_cue_file(&doc.value, pkg_name);
    let label = doc.display_name();
    let file_id = source_map.add_file(label, cue_src);
    loaded.packages[pkg_idx].files.push(LoadedFile {
        file_id,
        path: doc.path.clone(),
        header: ScannedFileHeader::default(),
    });
}

fn merge_diags(dst: &mut Vec<Diagnostic>, src: Vec<Diagnostic>) {
    for d in src {
        if !dst
            .iter()
            .any(|x| x.message == d.message && x.span == d.span)
        {
            dst.push(d);
        }
    }
}

struct EvalLoadedCueOnlyArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    ctx: &'a0 mut CliContext<'a1>,
    evaluator: &'a2 CueEvaluator,
    loaded: &'a3 LoadResult,
    source_map: InMemorySourceMap,
    base_diags: Vec<Diagnostic>,
    eval_options: &'a4 EvalOptions,
    expressions: &'a5 [String],
}

fn eval_loaded_cue_only(
    EvalLoadedCueOnlyArgs {
        ctx,
        evaluator,
        loaded,
        source_map,
        mut base_diags,
        eval_options,
        expressions,
    }: EvalLoadedCueOnlyArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<EvalBatch, CliError> {
    if expressions.is_empty() {
        let out = run_eval_loaded(RunEvalLoadedArgs {
            ctx,
            evaluator,
            loaded,
            source_map,
            options: eval_options,
        })?;
        merge_diags(&mut base_diags, out.diagnostics);
        return Ok(EvalBatch {
            items: out.roots,
            diagnostics: base_diags,
            source_map: out.source_map,
        });
    }

    let mut items = Vec::with_capacity(loaded.roots.len() * expressions.len());
    let mut all_diags = base_diags;
    let mut batch_map = source_map;

    for &ridx in &loaded.roots {
        let mut single_loaded = loaded.clone();
        single_loaded.roots = vec![ridx];
        for expr in expressions {
            let opts = eval_options.clone().with_expr(expr.clone());
            let out = run_eval_loaded(RunEvalLoadedArgs {
                ctx,
                evaluator,
                loaded: &single_loaded,
                source_map: batch_map,
                options: &opts,
            })?;
            merge_diags(&mut all_diags, out.diagnostics);
            batch_map = out.source_map;
            items.push((expr.clone(), out.value));
        }
    }

    Ok(EvalBatch {
        items,
        diagnostics: all_diags,
        source_map: batch_map,
    })
}

struct EvalDataAgainstSchemasArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    ctx: &'a0 mut CliContext<'a1>,
    evaluator: &'a2 CueEvaluator,
    base_loaded: &'a3 LoadResult,
    source_map: InMemorySourceMap,
    all_diags: Vec<Diagnostic>,
    eval_options: &'a4 EvalOptions,
    schemas: &'a5 [String],
    expressions: &'a6 [String],
    data_docs: Vec<DataDocument>,
    visit: Option<ValueVisitor<'a7>>,
}

#[allow(clippy::too_many_arguments)]
fn eval_data_against_schemas(
    EvalDataAgainstSchemasArgs {
        ctx,
        evaluator,
        base_loaded,
        source_map,
        mut all_diags,
        eval_options,
        schemas,
        expressions,
        data_docs,
        mut visit,
    }: EvalDataAgainstSchemasArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<EvalBatch, CliError> {
    let schema_expr = if schemas.len() == 1 {
        format!("({})", schemas[0])
    } else {
        schemas
            .iter()
            .map(|s| format!("({s})"))
            .collect::<Vec<_>>()
            .join(" & ")
    };

    let mut items = Vec::new();
    let mut batch_map = source_map;

    for doc in data_docs {
        let doc_expr = materialized_to_cue_expr(&doc.value);
        let combined = format!("({schema_expr}) & ({doc_expr})");
        let doc_opts = eval_options.clone().with_expr(combined);
        let doc_out = run_eval_loaded(RunEvalLoadedArgs {
            ctx,
            evaluator,
            loaded: base_loaded,
            source_map: batch_map,
            options: &doc_opts,
        })?;
        merge_diags(&mut all_diags, doc_out.diagnostics);
        batch_map = doc_out.source_map;

        if expressions.is_empty() {
            if let Some(consume) = &mut visit {
                consume(&doc_out.value);
            } else {
                items.push((doc.display_name(), doc_out.value));
            }
        } else {
            // If the unified schema+doc evaluated to a top-level bottom, propagate it directly
            // with its original source span.
            if rscue_core::ValueView::is_bottom(&doc_out.value) {
                for expr in expressions {
                    items.push((expr.clone(), doc_out.value.clone()));
                }
                continue;
            }
            let doc_cue = evaluated_value_to_cue_top_level(&doc_out.value)?;
            for expr in expressions {
                let expr_opts = eval_options.clone().with_expr(expr.clone());
                let expr_out = match evaluator.eval_source_with_map(&doc_cue, &expr_opts, batch_map)
                {
                    Ok(out) => out,
                    Err(err) => {
                        let diag = err.to_diagnostic();
                        ctx.emit_diagnostics(&[diag], &InMemorySourceMap::new())?;
                        return Err(CliError::Reported { count: 1 });
                    }
                };
                batch_map = expr_out.source_map;
                merge_diags(&mut all_diags, expr_out.diagnostics);
                items.push((expr.clone(), expr_out.value));
            }
        }
    }

    Ok(EvalBatch {
        items,
        diagnostics: all_diags,
        source_map: batch_map,
    })
}

fn evaluated_value_to_cue_top_level(val: &EvaluatedValue) -> Result<String, CliError> {
    use rscue_core::{ValueKind, ValueView};
    use rscue_export::{CueExporter, CueOptions, Exporter};

    let field_exporter = CueExporter::new(
        CueOptions::all()
            .with_top_level_braces(Braces::Yes)
            .with_bottom_comments(Show::No)
            .with_trailing_newline(TrailingNewline::No),
    );
    if val.kind() != ValueKind::Struct {
        return Ok(field_exporter.export_to_string(val)?);
    }

    let mut out = String::new();
    for i in 0..val.struct_len() {
        let Some((info, child)) = val.struct_field(i) else {
            continue;
        };
        if info.label_kind != rscue_core::LabelKind::Regular || info.is_optional {
            continue;
        }
        write_cue_label_name(&info.label, &mut out);
        out.push_str(": ");
        let child_cue = field_exporter.export_to_string(child)?;
        out.push_str(&child_cue);
        out.push('\n');
    }
    Ok(out)
}

struct RunEvalLoadedArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    ctx: &'a0 mut CliContext<'a1>,
    evaluator: &'a2 CueEvaluator,
    loaded: &'a3 LoadResult,
    source_map: InMemorySourceMap,
    options: &'a4 EvalOptions,
}

fn run_eval_loaded(
    RunEvalLoadedArgs {
        ctx,
        evaluator,
        loaded,
        source_map,
        options,
    }: RunEvalLoadedArgs<'_, '_, '_, '_, '_>,
) -> Result<EvalOutput, CliError> {
    match evaluator.eval_loaded(loaded, source_map, options) {
        Ok(out) => Ok(out),
        Err(err) => {
            let diag = err.to_diagnostic();
            ctx.emit_diagnostics(&[diag], &InMemorySourceMap::new())?;
            Err(CliError::Reported { count: 1 })
        }
    }
}

/// Checks whether `batch.diagnostics` has any `Severity::Error` diagnostics.
#[must_use]
pub fn has_diagnostic_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::RichDiagnosticRenderer;
    use crate::output::BufferSink;
    use crate::traits::CliContextNewArgs;
    use rscue_core::{MemoryFileSystem, ValueView};

    #[test]
    fn classify_inputs_handles_dirs_patterns_qualifiers_and_data_files() {
        let fs = MemoryFileSystem::new()
            .with_file("/repo/projects/rawkode.academy/env.cue", "package cuenv\n")
            .with_file("/repo/data.json", "{}")
            .with_file("/repo/cfg.yaml", "a: 1\n");

        // Empty defaults to "."
        let def = classify_inputs(Path::new("/repo"), &[], &fs);
        assert_eq!(def.cue_targets, vec!["."]);
        assert_eq!(def.data_files, Vec::<DataFileSpec>::new());

        // Directory with dot in name is NOT treated as data file
        let mixed = classify_inputs(
            Path::new("/repo"),
            &[
                "./projects/rawkode.academy".to_string(),
                "./projects/foo:cuenv".to_string(),
                "./...".to_string(),
                "a.cue".to_string(),
                "data.json".to_string(),
                "cfg.yaml".to_string(),
            ],
            &fs,
        );
        assert_eq!(
            mixed.cue_targets,
            vec![
                "./projects/rawkode.academy",
                "./projects/foo:cuenv",
                "./...",
                "a.cue",
            ]
        );
        assert_eq!(
            mixed.data_files,
            vec![
                DataFileSpec {
                    path: PathBuf::from("data.json"),
                    format: DataFormat::Json
                },
                DataFileSpec {
                    path: PathBuf::from("cfg.yaml"),
                    format: DataFormat::Yaml
                },
            ]
        );
    }

    #[test]
    fn mixed_cue_schema_and_json_yaml_evaluation_in_memory_fs() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/ws/schema.cue",
                "package cfg\n#Person: {\n    name: string\n    age: int & >=0\n}\n",
            )
            .with_file(
                "/ws/good.json",
                r#"{"name": "Alice", "age": 30, "package": "ok"}"#,
            )
            .with_file("/ws/bad.json", r#"{"name": "Bob", "age": -1}"#)
            .with_file("/ws/multi.yaml", "name: A\nage: 1\n---\nname: B\nage: 2\n");

        let mut stdout = BufferSink::new();
        let mut stderr = BufferSink::new();
        let renderer = RichDiagnosticRenderer::new();
        let mut ctx = CliContext::new(CliContextNewArgs {
            work_dir: PathBuf::from("/ws"),
            stdout: &mut stdout,
            stderr: &mut stderr,
            diag_renderer: &renderer,
        });
        let evaluator = CueEvaluator::new();
        let opts = EvalOptions::default();

        // Valid JSON against closed #Person schema (also checks `"package"` key escaping)
        let schemas_err = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &EvalRequest {
                inputs: &["schema.cue".into(), "bad.json".into()],
                eval_options: &opts,
                expressions: &[],
                schemas: &["#Person".into()],
                independent_data_docs: true,
                require_schema_for_data: true,
            },
        })
        .unwrap();
        assert!(
            !schemas_err.items[0].1.collect_errors().is_empty(),
            "negative age should fail #Person bound"
        );

        // Multi-document YAML validated against #Person
        let multi_ok = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &EvalRequest {
                inputs: &["schema.cue".into(), "multi.yaml".into()],
                eval_options: &opts,
                expressions: &[],
                schemas: &["#Person".into()],
                independent_data_docs: true,
                require_schema_for_data: true,
            },
        })
        .unwrap();
        assert_eq!(multi_ok.items.len(), 2);
        assert_eq!(
            multi_ok.items[0].1.lookup_field("name").unwrap().as_str(),
            Some("A")
        );
        assert_eq!(
            multi_ok.items[1].1.lookup_field("name").unwrap().as_str(),
            Some("B")
        );

        // `-d` + `-e` expression inside unified schema + json
        let with_expr = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &EvalRequest {
                inputs: &["schema.cue".into(), "multi.yaml".into()],
                eval_options: &opts,
                expressions: &["age + 10".into()],
                schemas: &["#Person".into()],
                independent_data_docs: false,
                require_schema_for_data: false,
            },
        })
        .unwrap();
        assert_eq!(with_expr.items.len(), 2);
        assert_eq!(with_expr.items[0].1.as_int().unwrap().to_string(), "11");
        assert_eq!(with_expr.items[1].1.as_int().unwrap().to_string(), "12");
    }

    #[test]
    fn batch_keeps_each_document_and_expression_source() {
        use rscue_core::SourceFile;

        let fs = MemoryFileSystem::new()
            .with_file("/ws/schema.cue", "age: int\n")
            .with_file("/ws/input.jsonl", "{\"age\":11}\n{\"age\":22}\n");
        let mut stdout = BufferSink::new();
        let mut stderr = BufferSink::new();
        let renderer = RichDiagnosticRenderer::new();
        let mut ctx = CliContext::new(CliContextNewArgs {
            work_dir: PathBuf::from("/ws"),
            stdout: &mut stdout,
            stderr: &mut stderr,
            diag_renderer: &renderer,
        });
        let evaluator = CueEvaluator::new();
        let req = EvalRequest {
            inputs: &["schema.cue".into(), "input.jsonl".into()],
            eval_options: &EvalOptions::default(),
            expressions: &[],
            schemas: &[],
            independent_data_docs: true,
            require_schema_for_data: true,
        };
        let batch = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &req,
        })
        .unwrap();
        let map = batch.source_map;
        for (path, age) in [("input.jsonl", "11"), ("input.jsonl#2", "22")] {
            let id = map.file_by_path(path).unwrap();
            assert!(map.get_file(id).unwrap().source().contains(age));
        }

        let expr_req = EvalRequest {
            expressions: &["age".into(), "age + 1".into()],
            schemas: &["{age: int}".into()],
            ..req
        };
        let batch = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &expr_req,
        })
        .unwrap();
        let ages: Vec<_> = batch
            .items
            .iter()
            .map(|(_, value)| value.as_int().unwrap().to_string())
            .collect();
        assert_eq!(ages, ["11", "12", "22", "23"]);
        for age in ["11", "22"] {
            assert!(
                batch
                    .source_map
                    .files()
                    .iter()
                    .any(|file| file.path() == "<eval-expr>" && file.source().contains(age))
            );
        }
    }

    #[test]
    fn standalone_json_and_yaml_data_to_cue_preserves_keywords_and_types() {
        let fs = MemoryFileSystem::new().with_file(
            "/ws/doc.json",
            r#"{"package": "main", "if": true, "count": 42, "ratio": 2.0, "arr": [1, 2]}"#,
        );
        let mut stdout = BufferSink::new();
        let mut stderr = BufferSink::new();
        let renderer = RichDiagnosticRenderer::new();
        let mut ctx = CliContext::new(CliContextNewArgs {
            work_dir: PathBuf::from("/ws"),
            stdout: &mut stdout,
            stderr: &mut stderr,
            diag_renderer: &renderer,
        });
        let evaluator = CueEvaluator::new();
        let opts = EvalOptions::default();

        let batch = execute_eval_request_with_fs(ExecuteEvalRequestWithFsArgs {
            ctx: &mut ctx,
            fs: &fs,
            evaluator: &evaluator,
            req: &EvalRequest {
                inputs: &["doc.json".into()],
                eval_options: &opts,
                expressions: &[],
                schemas: &[],
                independent_data_docs: false,
                require_schema_for_data: false,
            },
        })
        .unwrap();
        assert!(!has_diagnostic_errors(&batch.diagnostics));
        let root = &batch.items[0].1;
        assert_eq!(root.lookup_field("package").unwrap().as_str(), Some("main"));
        assert_eq!(root.lookup_field("if").unwrap().as_bool(), Some(true));
        assert_eq!(
            root.lookup_field("ratio").unwrap().kind(),
            rscue_core::ValueKind::Float
        );
    }
}
