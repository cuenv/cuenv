//! Native in-process (`RescueEvalRunner`) and compiled binary (`RescueBinaryRunner`)
//! implementations of [`TestCaseRunner`] for conformance and differential testing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rescue_core::diag::{Diagnostic, Severity};
use rescue_core::span::Span;
use rescue_core::vfs::{MemoryFileSystem, OsFileSystem};
use rescue_core::{InMemorySourceMap, PkgId, SourceFile, SourceMap, VecDiagnosticSink};
use rescue_eval::{CueEvaluator, EvalOptions};
use rescue_export::{
    CueExporter, CueOptions, Exporter, JsonExporter, JsonOptions, TextExporter, YamlExporter,
};
use rescue_hir::{Compiler, CueCompiler, HirArena, ParsedFile};
use rescue_loader::{CuePackageLoader, DefaultCueLoader, PackageLoader};
use rescue_syntax::parse_file;

use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, TestCaseRunner,
    exec_command_with_timeout,
};

/// Parsed CLI-style options extracted from [`TestCaseInput::extra_args`].
#[derive(Clone, Debug, Default)]
struct ParsedExtraArgs {
    eval: EvalOptions,
    escape_html: bool,
    concrete_false: bool,
    out_format: Option<String>,
    positional: Vec<String>,
}

fn parse_extra_args(case: &TestCaseInput) -> ParsedExtraArgs {
    let mut out = ParsedExtraArgs::default();
    out.eval.include_tests = case.include_tests;
    out.eval.load_options.build.include_tests = case.include_tests;

    let mut i = 0usize;
    let args = &case.extra_args;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(val) = arg.strip_prefix("-t=").or_else(|| arg.strip_prefix("--inject=")) {
            out.eval = out.eval.with_tag(val);
        } else if arg == "-t" || arg == "--inject" {
            if i + 1 < args.len() {
                i += 1;
                out.eval = out.eval.with_tag(&args[i]);
            }
        } else if arg == "-T" || arg == "--inject-vars" {
            out.eval.inject_vars = true;
        } else if let Some(val) = arg
            .strip_prefix("-e=")
            .or_else(|| arg.strip_prefix("--expression="))
        {
            out.eval.expression = Some(val.to_string());
        } else if arg == "-e" || arg == "--expression" {
            if i + 1 < args.len() {
                i += 1;
                out.eval.expression = Some(args[i].clone());
            }
        } else if let Some(val) = arg
            .strip_prefix("-p=")
            .or_else(|| arg.strip_prefix("--package="))
        {
            out.eval.package_name = Some(val.to_string());
        } else if arg == "-p" || arg == "--package" {
            if i + 1 < args.len() {
                i += 1;
                out.eval.package_name = Some(args[i].clone());
            }
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out.out_format = Some(val.to_string());
        } else if arg == "--out" {
            if i + 1 < args.len() {
                i += 1;
                out.out_format = Some(args[i].clone());
            }
        } else if arg == "--escape" {
            out.escape_html = true;
        } else if arg == "-a" || arg == "--all" {
            out.eval.all_definitions = true;
        } else if arg == "-c" || arg == "--concrete" {
            out.eval.concrete = true;
        } else if arg == "-c=false" || arg == "--concrete=false" {
            out.concrete_false = true;
        } else if arg == "--tests" {
            out.eval.include_tests = true;
            out.eval.load_options.build.include_tests = true;
        } else if arg == "--tools" {
            out.eval.include_tools = true;
            out.eval.load_options.build.include_tools = true;
        } else if !arg.starts_with('-') {
            out.positional.push(arg.to_string());
        }
        i += 1;
    }
    out
}

/// Native in-process [`TestCaseRunner`] backed by [`CueEvaluator`] and `rescue-export`.
#[derive(Debug, Default)]
pub struct RescueEvalRunner {
    evaluator: CueEvaluator,
    base_options: EvalOptions,
}

impl RescueEvalRunner {
    /// Creates a [`RescueEvalRunner`] with default [`EvalOptions`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`RescueEvalRunner`] with custom base [`EvalOptions`].
    pub fn with_options(base_options: EvalOptions) -> Self {
        Self {
            evaluator: CueEvaluator::new(),
            base_options,
        }
    }

    fn merge_options(&self, extra: &ParsedExtraArgs) -> EvalOptions {
        let mut opts = self.base_options.clone();
        opts.tags.extend(extra.eval.tags.iter().cloned());
        opts.inject_vars |= extra.eval.inject_vars;
        opts.include_tests |= extra.eval.include_tests;
        opts.include_tools |= extra.eval.include_tools;
        opts.concrete |= extra.eval.concrete;
        opts.all_definitions |= extra.eval.all_definitions;
        if extra.eval.expression.is_some() {
            opts.expression = extra.eval.expression.clone();
        }
        if extra.eval.package_name.is_some() {
            opts.package_name = extra.eval.package_name.clone();
        }
        opts.load_options.build.include_tests |= opts.include_tests;
        opts.load_options.build.include_tools |= opts.include_tools;
        opts
    }

    fn run_parse_only_dir(&self, work_dir: &Path, target: &str, opts: &EvalOptions) -> CaseOutcome {
        let t0 = Instant::now();
        let mut loader = DefaultCueLoader::default();
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let targets = if target.is_empty() { vec!["."] } else { vec![target] };
        let res = loader.load_args(work_dir, &targets, &opts.load_options, &mut source_map, &mut diags);
        finish_parse_only(res, &source_map, diags, t0.elapsed().as_secs_f64() * 1000.0)
    }

    fn run_parse_only_fs(
        &self,
        fs: MemoryFileSystem,
        work_dir: &Path,
        target: &str,
        opts: &EvalOptions,
    ) -> CaseOutcome {
        let t0 = Instant::now();
        let mut loader = CuePackageLoader::with_offline_fs(fs);
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let targets = if target.is_empty() { vec!["."] } else { vec![target] };
        let res = loader.load_args(work_dir, &targets, &opts.load_options, &mut source_map, &mut diags);
        finish_parse_only(res, &source_map, diags, t0.elapsed().as_secs_f64() * 1000.0)
    }
}

fn finish_parse_only(
    load_res: Result<rescue_loader::LoadResult, rescue_loader::LoaderError>,
    source_map: &InMemorySourceMap,
    mut diags: VecDiagnosticSink,
    _load_ms: f64,
) -> CaseOutcome {
    let t0 = Instant::now();
    let loaded = match load_res {
        Ok(l) => l,
        Err(e) => {
            let diag = e.to_diagnostic();
            return CaseOutcome {
                passed: false,
                skipped: false,
                exit_code: 1,
                stdout: String::new(),
                stderr: e.to_string(),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                diagnostics: vec![diag],
                failure_reason: Some(e.to_string()),
            };
        }
    };

    let mut parsed_files = Vec::new();
    for pkg in &loaded.packages {
        for lf in &pkg.files {
            let src = source_map
                .get_file(lf.file_id)
                .map(|sf| sf.source())
                .unwrap_or("");
            let (file, arena) = parse_file(lf.file_id, src, &mut diags);
            parsed_files.push((file, arena));
        }
    }

    let mut hir = HirArena::new();
    let mut compiler = CueCompiler::new();
    let mut idx_cursor = 0usize;
    for (pidx, pkg) in loaded.packages.iter().enumerate() {
        let count = pkg.files.len();
        let slice = &parsed_files[idx_cursor..idx_cursor + count];
        idx_cursor += count;
        let pfs: Vec<ParsedFile<'_>> = slice
            .iter()
            .map(|(f, a)| ParsedFile::new(f, a))
            .collect();
        let _ = compiler.compile_package(&pfs, PkgId::new(pidx as u32), &mut hir, &mut diags);
    }

    let diagnostics = diags.into_diagnostics();
    let has_err = diagnostics.iter().any(|d| d.severity == Severity::Error);
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if has_err {
        let summary = diagnostics
            .iter()
            .find(|d| d.severity == Severity::Error)
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "parse/compile error".to_string());
        CaseOutcome {
            passed: false,
            skipped: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: summary.clone(),
            elapsed_ms,
            diagnostics,
            failure_reason: Some(summary),
        }
    } else {
        CaseOutcome::ok(String::new(), elapsed_ms)
    }
}

fn txtar_target(archive: &crate::txtar::TxtarArchive) -> String {
    if archive.cue_files().count() == 1
        && !archive.files.iter().any(|f| f.name == "cue.mod/module.cue")
    {
        let only = archive.cue_files().next().expect("count == 1");
        format!("./{}", only.name)
    } else {
        ".".to_string()
    }
}

fn format_eval_output(
    command: CueCommand,
    extra: &ParsedExtraArgs,
    out: rescue_eval::EvalOutput,
    elapsed_ms: f64,
) -> CaseOutcome {
    let diag_errors: Vec<Diagnostic> = out
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .cloned()
        .collect();

    if !diag_errors.is_empty() {
        let stderr = diag_errors
            .iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let reason = diag_errors
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "evaluation diagnostic error".to_string());
        return CaseOutcome {
            passed: false,
            skipped: false,
            exit_code: 1,
            stdout: String::new(),
            stderr,
            elapsed_ms,
            diagnostics: out.diagnostics,
            failure_reason: Some(reason),
        };
    }

    match command {
        CueCommand::ExportJson => {
            let exporter = JsonExporter::new(JsonOptions::pretty().with_escape_html(extra.escape_html));
            match exporter.export_to_string(&out.value) {
                Ok(stdout) => CaseOutcome {
                    passed: true,
                    skipped: false,
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                    elapsed_ms,
                    diagnostics: out.diagnostics,
                    failure_reason: None,
                },
                Err(err) => {
                    let msg = err.to_string();
                    CaseOutcome {
                        passed: false,
                        skipped: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: msg.clone(),
                        elapsed_ms,
                        diagnostics: out.diagnostics,
                        failure_reason: Some(msg),
                    }
                }
            }
        }
        CueCommand::ExportYaml => match YamlExporter::default().export_to_string(&out.value) {
            Ok(stdout) => CaseOutcome {
                passed: true,
                skipped: false,
                exit_code: 0,
                stdout,
                stderr: String::new(),
                elapsed_ms,
                diagnostics: out.diagnostics,
                failure_reason: None,
            },
            Err(err) => {
                let msg = err.to_string();
                CaseOutcome {
                    passed: false,
                    skipped: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: msg.clone(),
                    elapsed_ms,
                    diagnostics: out.diagnostics,
                    failure_reason: Some(msg),
                }
            }
        },
        CueCommand::Eval => {
            let errs = out.value.collect_errors();
            if out.has_errors() || !errs.is_empty() {
                let msg = errs
                    .first()
                    .map(|e| e.message.clone().into_owned())
                    .unwrap_or_else(|| "evaluation error (_|_)".to_string());
                return CaseOutcome {
                    passed: false,
                    skipped: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: msg.clone(),
                    elapsed_ms,
                    diagnostics: out.diagnostics,
                    failure_reason: Some(msg),
                };
            }
            let opts = if extra.eval.concrete {
                CueOptions::export().with_all(extra.eval.all_definitions)
            } else if extra.eval.all_definitions {
                CueOptions::all()
            } else {
                CueOptions::eval()
            };
            let res = match extra.out_format.as_deref() {
                Some("json") => JsonExporter::new(JsonOptions::pretty().with_escape_html(extra.escape_html))
                    .export_to_string(&out.value),
                Some("yaml") | Some("yml") => YamlExporter::default().export_to_string(&out.value),
                Some("text") | Some("txt") => TextExporter::default().export_to_string(&out.value),
                _ => CueExporter::new(opts).export_to_string(&out.value),
            };
            match res {
                Ok(stdout) => CaseOutcome {
                    passed: true,
                    skipped: false,
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                    elapsed_ms,
                    diagnostics: out.diagnostics,
                    failure_reason: None,
                },
                Err(err) => {
                    let msg = err.to_string();
                    CaseOutcome {
                        passed: false,
                        skipped: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: msg.clone(),
                        elapsed_ms,
                        diagnostics: out.diagnostics,
                        failure_reason: Some(msg),
                    }
                }
            }
        }
        CueCommand::Vet => {
            let errs = out.value.collect_errors();
            if out.has_errors() || !errs.is_empty() {
                let msg = errs
                    .first()
                    .map(|e| e.message.clone().into_owned())
                    .unwrap_or_else(|| "validation error (_|_)".to_string());
                return CaseOutcome {
                    passed: false,
                    skipped: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: msg.clone(),
                    elapsed_ms,
                    diagnostics: out.diagnostics,
                    failure_reason: Some(msg),
                };
            }
            if !extra.concrete_false {
                if let Err(err) = JsonExporter::default().export_to_string(&out.value) {
                    let msg = err.to_string();
                    return CaseOutcome {
                        passed: false,
                        skipped: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: msg.clone(),
                        elapsed_ms,
                        diagnostics: out.diagnostics,
                        failure_reason: Some(msg),
                    };
                }
            }
            CaseOutcome {
                passed: true,
                skipped: false,
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                elapsed_ms,
                diagnostics: out.diagnostics,
                failure_reason: None,
            }
        }
        CueCommand::Parse => unreachable!("handled before eval"),
    }
}

impl TestCaseRunner for RescueEvalRunner {
    fn name(&self) -> &str {
        "rescue"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        let extra = parse_extra_args(case);
        let opts = self.merge_options(&extra);

        if let CaseSource::Txtar { archive, .. } = &case.source
            && (archive.directives.is_skipped_for(self.name())
                || archive.cue_files().next().is_none())
        {
            return Ok(CaseOutcome::skipped("archive skipped or has no .cue files"));
        }

        match &case.source {
            CaseSource::DiskTarget { work_dir, target } => {
                if case.command == CueCommand::Parse {
                    return Ok(self.run_parse_only_dir(work_dir, target, &opts));
                }
                let mut targets: Vec<&str> = Vec::new();
                if !target.is_empty() {
                    targets.push(target.as_str());
                }
                for p in &extra.positional {
                    targets.push(p.as_str());
                }
                let t0 = Instant::now();
                let res = self.evaluator.eval_dir(work_dir, &targets, &opts);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(match res {
                    Ok(out) => format_eval_output(case.command, &extra, out, elapsed_ms),
                    Err(e) => {
                        let msg = e.to_string();
                        CaseOutcome {
                            passed: false,
                            skipped: false,
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: msg.clone(),
                            elapsed_ms,
                            diagnostics: vec![e.to_diagnostic()],
                            failure_reason: Some(msg),
                        }
                    }
                })
            }
            CaseSource::Txtar { archive, .. } => {
                let fs = MemoryFileSystem::new();
                let root = Path::new("/case");
                archive.materialize_into_vfs(root, &fs);
                let target = txtar_target(archive);
                if case.command == CueCommand::Parse {
                    return Ok(self.run_parse_only_fs(fs, root, &target, &opts));
                }
                let t0 = Instant::now();
                let res = self.evaluator.eval_fs(fs, root, &[&target], &opts);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(match res {
                    Ok(out) => format_eval_output(case.command, &extra, out, elapsed_ms),
                    Err(e) => {
                        let msg = e.to_string();
                        CaseOutcome {
                            passed: false,
                            skipped: false,
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: msg.clone(),
                            elapsed_ms,
                            diagnostics: vec![e.to_diagnostic()],
                            failure_reason: Some(msg),
                        }
                    }
                })
            }
            CaseSource::InlineFiles { files, target, .. } => {
                let fs = MemoryFileSystem::new();
                let root = Path::new("/case");
                fs.add_dir(root);
                for (rel, body) in files {
                    fs.add_file(root.join(rel), body.as_bytes());
                }
                if case.command == CueCommand::Parse {
                    return Ok(self.run_parse_only_fs(fs, root, target, &opts));
                }
                let t0 = Instant::now();
                let res = self.evaluator.eval_fs(fs, root, &[target.as_str()], &opts);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(match res {
                    Ok(out) => format_eval_output(case.command, &extra, out, elapsed_ms),
                    Err(e) => {
                        let msg = e.to_string();
                        CaseOutcome {
                            passed: false,
                            skipped: false,
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: msg.clone(),
                            elapsed_ms,
                            diagnostics: vec![e.to_diagnostic()],
                            failure_reason: Some(msg),
                        }
                    }
                })
            }
        }
    }
}

/// [`TestCaseRunner`] invoking a compiled `rescue` CLI executable end-to-end.
#[derive(Clone, Debug)]
pub struct RescueBinaryRunner {
    rescue_bin: PathBuf,
}

impl RescueBinaryRunner {
    /// Discovers `RESCUE_BIN`, then `target/release/rescue`, then `target/debug/rescue`, else `"rescue"`.
    pub fn discover() -> Option<Self> {
        if let Ok(explicit) = std::env::var("RESCUE_BIN")
            && !explicit.is_empty()
        {
            let p = PathBuf::from(explicit);
            if p.exists() {
                return Some(Self { rescue_bin: p });
            }
        }
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(ws_root) = manifest_dir.parent().and_then(|p| p.parent()) {
            for profile in ["release", "debug"] {
                let candidate = ws_root.join("target").join(profile).join("rescue");
                if candidate.exists() {
                    return Some(Self {
                        rescue_bin: candidate,
                    });
                }
            }
        }
        None
    }

    pub fn with_bin(rescue_bin: impl Into<PathBuf>) -> Self {
        Self {
            rescue_bin: rescue_bin.into(),
        }
    }

    pub fn bin_path(&self) -> &Path {
        &self.rescue_bin
    }

    fn invoke(
        &self,
        work_dir: &Path,
        command: CueCommand,
        target: &str,
        extra_args: &[String],
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        let mut cmd = Command::new(&self.rescue_bin);
        cmd.current_dir(work_dir);
        cmd.args(command.cue_cli_args());
        for arg in extra_args {
            cmd.arg(arg);
        }
        if !target.is_empty() {
            cmd.arg(target);
        }
        let exec = exec_command_with_timeout(&mut cmd, timeout)?;
        let mut diagnostics = Vec::new();
        if !exec.passed && !exec.stderr.trim().is_empty() {
            diagnostics.push(Diagnostic::error(Span::dummy(), exec.stderr.trim().to_string()));
        }
        let failure_reason = if exec.timed_out {
            let ms = timeout.map_or(exec.elapsed_ms, |d| d.as_secs_f64() * 1000.0);
            Some(format!("timed out after {ms:.0} ms"))
        } else {
            (!exec.passed).then(|| {
                exec.stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("non-zero exit code")
                    .trim()
                    .to_string()
            })
        };
        Ok((
            CaseOutcome {
                passed: exec.passed,
                skipped: false,
                exit_code: exec.exit_code,
                stdout: exec.stdout,
                stderr: exec.stderr,
                elapsed_ms: exec.elapsed_ms,
                diagnostics,
                failure_reason,
            },
            exec.timed_out,
        ))
    }

    /// Executes `case` in a child `rescue` CLI process bounded by an optional `timeout`.
    ///
    /// Returns `(outcome, timed_out)`.
    pub fn run_case_with_timeout(
        &self,
        case: &TestCaseInput,
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        match &case.source {
            CaseSource::DiskTarget { work_dir, target } => {
                self.invoke(work_dir, case.command, target, &case.extra_args, timeout)
            }
            CaseSource::Txtar { archive, .. } => {
                if archive.directives.is_skipped_for(self.name())
                    || archive.cue_files().next().is_none()
                {
                    return Ok((
                        CaseOutcome::skipped("archive skipped or has no .cue files"),
                        false,
                    ));
                }
                let fs = OsFileSystem;
                let _ = fs;
                let temp = TempDirGuard::new("cli-txtar")?;
                for file in archive.input_files() {
                    temp.write_file(&file.name, file.data.as_bytes())?;
                }
                let target = txtar_target(archive);
                self.invoke(temp.path(), case.command, &target, &case.extra_args, timeout)
            }
            CaseSource::InlineFiles { files, target, .. } => {
                let temp = TempDirGuard::new("cli-inline")?;
                for (rel, content) in files {
                    temp.write_file(rel, content.as_bytes())?;
                }
                self.invoke(temp.path(), case.command, target, &case.extra_args, timeout)
            }
        }
    }
}

impl TestCaseRunner for RescueBinaryRunner {
    fn name(&self) -> &str {
        "rescue-cli"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        Ok(self.run_case_with_timeout(case, None)?.0)
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> std::io::Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rescue-conf-{prefix}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, bytes)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Loads all non-empty targets (both passing and failing) from a [`crate::BaselineReport`].
pub fn all_baseline_export_cases(report: &crate::BaselineReport) -> Vec<(TestCaseInput, bool, Option<String>)> {
    let mut cases = Vec::new();
    for (repo_name, repo) in &report.repos {
        for pkg in &repo.packages {
            let work_dir = match &pkg.module_root {
                Some(sub) => repo.path.join(sub),
                None => repo.path.clone(),
            };
            let id = format!("{repo_name}:{}", pkg.target);
            let case = TestCaseInput::disk(id, work_dir, pkg.target.clone(), CueCommand::ExportJson);
            cases.push((case, pkg.export.ok, pkg.failure_category.clone()));
        }
    }
    cases
}
