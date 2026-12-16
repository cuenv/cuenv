//! Native in-process (`RscueEvalRunner`) and compiled binary (`RscueBinaryRunner`)
//! implementations of [`TestCaseRunner`] for conformance and differential testing.

use rscue_evaluator::session::CueEvaluatorEvalFsArgs;
use rscue_export::options::{All, EscapeHtml};
use rscue_hir::compile::CompilerCompilePackageArgs;
use rscue_loader::loader::PackageLoaderLoadArgsArgs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rscue_core::diag::{Diagnostic, Severity};
use rscue_core::vfs::MemoryFileSystem;
use rscue_core::{InMemorySourceMap, PkgId, SourceFile, SourceMap, VecDiagnosticSink};
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::{
    CueExporter, CueOptions, Exporter, JsonExporter, JsonOptions, TextExporter, YamlExporter,
};
use rscue_hir::{Compiler, CueCompiler, HirArena, ParsedFile};
use rscue_loader::{CuePackageLoader, DefaultCueLoader, PackageLoader};
use rscue_parser::parse_file;

use crate::cli_runner::run_cli_case;
use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, TestCaseInputDiskArgs,
    TestCaseRunner,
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
        if let Some(val) = arg
            .strip_prefix("-t=")
            .or_else(|| arg.strip_prefix("--inject="))
        {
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

/// Native in-process [`TestCaseRunner`] backed by [`CueEvaluator`] and `rscue-export`.
#[derive(Debug, Default)]
pub struct RscueEvalRunner {
    evaluator: CueEvaluator,
    base_options: EvalOptions,
}

struct RscueEvalRunnerRunParseOnlyFsArgs<'a0, 'a1, 'a2> {
    fs: MemoryFileSystem,
    work_dir: &'a0 Path,
    target: &'a1 str,
    opts: &'a2 EvalOptions,
}

impl RscueEvalRunner {
    /// Creates a [`RscueEvalRunner`] with default [`EvalOptions`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`RscueEvalRunner`] with custom base [`EvalOptions`].
    #[must_use]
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
            opts.expression.clone_from(&extra.eval.expression);
        }
        if extra.eval.package_name.is_some() {
            opts.package_name.clone_from(&extra.eval.package_name);
        }
        opts.load_options.build.include_tests |= opts.include_tests;
        opts.load_options.build.include_tools |= opts.include_tools;
        opts
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn run_parse_only_dir(&self, work_dir: &Path, target: &str, opts: &EvalOptions) -> CaseOutcome {
        let t0 = Instant::now();
        let mut loader = DefaultCueLoader::default();
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let targets = if target.is_empty() {
            vec!["."]
        } else {
            vec![target]
        };
        let res = loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &targets,
            options: &opts.load_options,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        });
        finish_parse_only(FinishParseOnlyArgs {
            load_res: res,
            source_map: &source_map,
            diags,
            _load_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn run_parse_only_fs(
        &self,
        RscueEvalRunnerRunParseOnlyFsArgs {
            fs,
            work_dir,
            target,
            opts,
        }: RscueEvalRunnerRunParseOnlyFsArgs<'_, '_, '_>,
    ) -> CaseOutcome {
        let t0 = Instant::now();
        let mut loader = CuePackageLoader::with_offline_fs(fs);
        let mut source_map = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let targets = if target.is_empty() {
            vec!["."]
        } else {
            vec![target]
        };
        let res = loader.load_args(PackageLoaderLoadArgsArgs {
            working_dir: work_dir,
            args: &targets,
            options: &opts.load_options,
            source_map: &mut source_map,
            diagnostics: &mut diags,
        });
        finish_parse_only(FinishParseOnlyArgs {
            load_res: res,
            source_map: &source_map,
            diags,
            _load_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

struct FinishParseOnlyArgs<'a0> {
    load_res: Result<rscue_loader::LoadResult, rscue_loader::LoaderError>,
    source_map: &'a0 InMemorySourceMap,
    diags: VecDiagnosticSink,
    _load_ms: f64,
}

fn finish_parse_only(
    FinishParseOnlyArgs {
        load_res,
        source_map,
        mut diags,
        _load_ms,
    }: FinishParseOnlyArgs<'_>,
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
            let src = source_map.get_file(lf.file_id).map_or("", |sf| sf.source());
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
        let pfs: Vec<ParsedFile<'_>> = slice.iter().map(|(f, a)| ParsedFile::new(f, a)).collect();
        let _ = compiler.compile_package(CompilerCompilePackageArgs {
            files: &pfs,
            pkg_id: PkgId::new(u32::try_from(pidx).unwrap_or(u32::MAX)),
            hir: &mut hir,
            diags: &mut diags,
        });
    }

    let diagnostics = diags.into_diagnostics();
    let has_err = diagnostics.iter().any(|d| d.severity == Severity::Error);
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if has_err {
        let summary = diagnostics
            .iter()
            .find(|d| d.severity == Severity::Error)
            .map_or_else(|| "parse/compile error".to_string(), |d| d.message.clone());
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

struct FormatEvalOutputArgs<'a0> {
    command: CueCommand,
    extra: &'a0 ParsedExtraArgs,
    out: rscue_evaluator::EvalOutput,
    elapsed_ms: f64,
}

fn format_eval_output(
    FormatEvalOutputArgs {
        command,
        extra,
        out,
        elapsed_ms,
    }: FormatEvalOutputArgs<'_>,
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
        let reason = diag_errors.first().map_or_else(
            || "evaluation diagnostic error".to_string(),
            |d| d.message.clone(),
        );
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
            let exporter = JsonExporter::new(JsonOptions::pretty().with_escape_html(
                if extra.escape_html {
                    EscapeHtml::Yes
                } else {
                    EscapeHtml::No
                },
            ));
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
                let msg = errs.first().map_or_else(
                    || "evaluation error (_|_)".to_string(),
                    |e| e.message.clone().into_owned(),
                );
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
                CueOptions::export().with_all(if extra.eval.all_definitions {
                    All::Yes
                } else {
                    All::No
                })
            } else if extra.eval.all_definitions {
                CueOptions::all()
            } else {
                CueOptions::eval()
            };
            let res = match extra.out_format.as_deref() {
                Some("json") => JsonExporter::new(JsonOptions::pretty().with_escape_html(
                    if extra.escape_html {
                        EscapeHtml::Yes
                    } else {
                        EscapeHtml::No
                    },
                ))
                .export_to_string(&out.value),
                Some("yaml" | "yml") => YamlExporter::default().export_to_string(&out.value),
                Some("text" | "txt") => TextExporter::default().export_to_string(&out.value),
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
                let msg = errs.first().map_or_else(
                    || "validation error (_|_)".to_string(),
                    |e| e.message.clone().into_owned(),
                );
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
            if !extra.concrete_false
                && let Err(err) = JsonExporter::default().export_to_string(&out.value)
            {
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

impl TestCaseRunner for RscueEvalRunner {
    fn name(&self) -> &str {
        "rscue"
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
                    Ok(out) => format_eval_output(FormatEvalOutputArgs {
                        command: case.command,
                        extra: &extra,
                        out,
                        elapsed_ms,
                    }),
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
                let target = archive.cli_target();
                if case.command == CueCommand::Parse {
                    return Ok(self.run_parse_only_fs(RscueEvalRunnerRunParseOnlyFsArgs {
                        fs,
                        work_dir: root,
                        target: &target,
                        opts: &opts,
                    }));
                }
                let t0 = Instant::now();
                let res = self.evaluator.eval_fs(CueEvaluatorEvalFsArgs {
                    fs,
                    work_dir: root,
                    targets: &[&target],
                    options: &opts,
                });
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(match res {
                    Ok(out) => format_eval_output(FormatEvalOutputArgs {
                        command: case.command,
                        extra: &extra,
                        out,
                        elapsed_ms,
                    }),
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
                    return Ok(self.run_parse_only_fs(RscueEvalRunnerRunParseOnlyFsArgs {
                        fs,
                        work_dir: root,
                        target,
                        opts: &opts,
                    }));
                }
                let t0 = Instant::now();
                let res = self.evaluator.eval_fs(CueEvaluatorEvalFsArgs {
                    fs,
                    work_dir: root,
                    targets: &[target.as_str()],
                    options: &opts,
                });
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(match res {
                    Ok(out) => format_eval_output(FormatEvalOutputArgs {
                        command: case.command,
                        extra: &extra,
                        out,
                        elapsed_ms,
                    }),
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

/// [`TestCaseRunner`] invoking a compiled `rscue` CLI executable end-to-end.
#[derive(Clone, Debug)]
pub struct RscueBinaryRunner {
    rscue_bin: PathBuf,
}

impl RscueBinaryRunner {
    /// Discovers `RSCUE_BIN`, then `target/release/rscue`, then `target/debug/rscue`, else `"rscue"`.
    #[must_use]
    pub fn discover() -> Option<Self> {
        if let Ok(explicit) = std::env::var("RSCUE_BIN")
            && !explicit.is_empty()
        {
            let p = PathBuf::from(explicit);
            if p.exists() {
                return Some(Self { rscue_bin: p });
            }
        }
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(ws_root) = manifest_dir.parent().and_then(|p| p.parent()) {
            for profile in ["release", "debug"] {
                let candidate = ws_root.join("target").join(profile).join("rscue");
                if candidate.exists() {
                    return Some(Self {
                        rscue_bin: candidate,
                    });
                }
            }
        }
        None
    }

    /// Sets the bin.
    pub fn with_bin(rscue_bin: impl Into<PathBuf>) -> Self {
        Self {
            rscue_bin: rscue_bin.into(),
        }
    }

    #[must_use]
    /// Returns the bin path.
    pub fn bin_path(&self) -> &Path {
        &self.rscue_bin
    }

    /// Executes `case` in a child `rscue` CLI process bounded by an optional `timeout`.
    ///
    /// Returns `(outcome, timed_out)`.
    ///
    /// # Errors
    ///
    /// Returns an error if run case with timeout fails.
    pub fn run_case_with_timeout(
        &self,
        case: &TestCaseInput,
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        if let CaseSource::Txtar { archive, .. } = &case.source
            && (archive.directives.is_skipped_for(self.name())
                || archive.cue_files().next().is_none())
        {
            return Ok((
                CaseOutcome::skipped("archive skipped or has no .cue files"),
                false,
            ));
        }
        run_cli_case(&self.rscue_bin, case, timeout)
    }
}

impl TestCaseRunner for RscueBinaryRunner {
    fn name(&self) -> &str {
        "rscue-cli"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        Ok(self.run_case_with_timeout(case, None)?.0)
    }
}

/// Loads all non-empty targets (both passing and failing) from a [`crate::BaselineReport`].
#[must_use]
pub fn all_baseline_export_cases(
    report: &crate::BaselineReport,
) -> Vec<(TestCaseInput, bool, Option<String>)> {
    let mut cases = Vec::new();
    for (repo_name, repo) in &report.repos {
        for pkg in &repo.packages {
            let work_dir = match &pkg.module_root {
                Some(sub) => repo.path.join(sub),
                None => repo.path.clone(),
            };
            let id = format!("{repo_name}:{}", pkg.target);
            let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                id,
                work_dir,
                target: pkg.target.clone(),
                command: CueCommand::ExportJson,
            });
            cases.push((case, pkg.export.ok, pkg.failure_category.clone()));
        }
    }
    cases
}
