//! Tests.
#![expect(
    clippy::panic,
    clippy::print_stderr,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_hir::compile::{CompilerCompileFileArgs, CompilerCompilePackageArgs};
use rscue_parser::parser::ParserParseFileArgs;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rscue_core::{
    DiagnosticSink, InMemorySourceMap, PkgId, SourceFile, SourceMap, VecDiagnosticSink,
};
use rscue_hir::visit::HirVisitor;
use rscue_hir::{
    Compiler, CompilerConfig, CueCompiler, HirArena, HirExprId, HirFieldId, HirPackageId,
    ParsedFile,
};
use rscue_parser::{AstArena, CueParser, File, Parser};

struct SanityHirVisitor {
    exprs: usize,
    fields: usize,
}

impl HirVisitor for SanityHirVisitor {
    fn visit_expr(&mut self, arena: &HirArena, expr_id: HirExprId) {
        self.exprs += 1;
        rscue_hir::visit::walk_expr(self, arena, expr_id);
    }

    fn visit_field(&mut self, arena: &HirArena, field_id: HirFieldId) {
        self.fields += 1;
        rscue_hir::visit::walk_field(self, arena, field_id);
    }
}

fn collect_cue_files(root: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(root)
        .unwrap_or_else(|e| panic!("failed to read dir {}: {e}", root.display()));
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        let file_type = entry.file_type().unwrap();
        if file_type.is_dir() {
            if path.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            collect_cue_files(&path, out);
        } else if file_type.is_file() && path.extension().is_some_and(|e| e == "cue") {
            out.push(path);
        }
    }
}

fn find_nearest_mod_root(dir: &Path, repo_root: &Path) -> PathBuf {
    let mut cur = dir.to_path_buf();
    loop {
        if cur.join("cue.mod").exists() {
            return cur;
        }
        if cur == repo_root {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    repo_root.to_path_buf()
}

fn compile_corpus(root: &str, expected_count: usize) {
    struct ParsedEntry {
        path: PathBuf,
        file: File,
        ast: AstArena,
        pkg_name: Option<String>,
    }

    let root_path = Path::new(root);
    if !root_path.is_dir() {
        return;
    }

    let mut files = Vec::new();
    collect_cue_files(root_path, &mut files);
    files.sort();
    assert_eq!(
        files.len(),
        expected_count,
        "unexpected .cue file count in {root}"
    );

    let mut source_map = InMemorySourceMap::new();
    let mut parser = CueParser::new();

    let mut parsed_entries = Vec::with_capacity(files.len());
    for path in &files {
        let src = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let fid = source_map.add_file(path.display().to_string(), src);
        let sref = source_map.get_file(fid).unwrap();
        let mut ast = AstArena::with_source_hint(sref.source().len());
        let mut pdiags = VecDiagnosticSink::new();
        let file = parser.parse_file(ParserParseFileArgs {
            file_id: fid,
            source: sref.source(),
            arena: &mut ast,
            diags: &mut pdiags,
        });
        assert!(
            !pdiags.has_errors(),
            "parse failure in {}: {:?}",
            path.display(),
            pdiags.diagnostics()
        );
        let pkg_name = file
            .package
            .as_ref()
            .map(|p| ast.str(p.name.name).to_owned());
        parsed_entries.push(ParsedEntry {
            path: path.clone(),
            file,
            ast,
            pkg_name,
        });
    }

    // 1. File-by-file compilation in permissive mode (handles files belonging to multi-file packages).
    let mut permissive_compiler = CueCompiler::with_config(CompilerConfig {
        permissive_unresolved: true,
        check_pattern_self_refs: true,
    });
    let mut file_failures = Vec::new();
    let mut total_exprs = 0usize;
    let mut total_fields = 0usize;

    for (idx, entry) in parsed_entries.iter().enumerate() {
        let mut hir = HirArena::with_capacity_hint(entry.ast.expr_count() * 16);
        let mut diags = VecDiagnosticSink::new();
        let pkg_id: HirPackageId = permissive_compiler.compile_file(CompilerCompileFileArgs {
            file: &entry.file,
            ast: &entry.ast,
            pkg_id: PkgId::new(u32::try_from(idx).unwrap_or(u32::MAX) + 1),
            hir: &mut hir,
            diags: &mut diags,
        });
        if diags.has_errors() {
            for d in diags.diagnostics() {
                let lc = source_map
                    .lookup_line_col(d.span.file, d.span.start)
                    .map_or_else(|| "?:?".into(), |lc| format!("{lc}"));
                file_failures.push(format!(
                    "[permissive] {}:{}: {:?} {}",
                    entry.path.display(),
                    lc,
                    d.code,
                    d.message
                ));
            }
        } else {
            let mut visitor = SanityHirVisitor {
                exprs: 0,
                fields: 0,
            };
            visitor.visit_package(&hir, pkg_id);
            total_exprs += visitor.exprs;
            total_fields += visitor.fields;
        }
    }

    assert!(
        file_failures.is_empty(),
        "permissive HIR compilation failures in {root}:\n{}",
        file_failures.join("\n")
    );
    assert!(total_fields > 0 && total_exprs > 0);

    // 2. Package-grouped compilation in STRICT mode (including ancestor inheritance within module root)!
    // Build index from (dir, pkg_name) -> entry indices (excluding dotfiles, `_test.cue`, and `cue.mod/*`).
    let mut dir_pkg_index: BTreeMap<(PathBuf, String), Vec<usize>> = BTreeMap::new();
    let mut package_targets: BTreeSet<(PathBuf, String)> = BTreeSet::new();

    for (idx, entry) in parsed_entries.iter().enumerate() {
        let file_name = entry
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let in_cue_mod = entry.path.components().any(|c| c.as_os_str() == "cue.mod");
        if in_cue_mod
            || file_name.starts_with('.')
            || file_name.starts_with('_')
            || file_name.ends_with("_test.cue")
        {
            continue;
        }
        let Some(pkg_name) = &entry.pkg_name else {
            continue;
        };
        let dir = entry.path.parent().unwrap().to_path_buf();
        dir_pkg_index
            .entry((dir.clone(), pkg_name.clone()))
            .or_default()
            .push(idx);
        package_targets.insert((dir, pkg_name.clone()));
    }

    let mut strict_compiler = CueCompiler::new();
    let mut strict_failures = Vec::new();
    let mut strict_pkg_count = 0usize;

    for (pkg_dir, pkg_name) in package_targets {
        // Skip testdata/invalid or schema-compat/reject if any ever intentionally had bad scoping
        let mod_root = find_nearest_mod_root(&pkg_dir, root_path);
        let mut chain_dirs = Vec::new();
        let mut cur = pkg_dir.clone();
        loop {
            chain_dirs.push(cur.clone());
            if cur == mod_root {
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent.to_path_buf();
        }
        chain_dirs.reverse();

        let mut pkg_file_indices = Vec::new();
        for dir in chain_dirs {
            if let Some(indices) = dir_pkg_index.get(&(dir, pkg_name.clone())) {
                pkg_file_indices.extend_from_slice(indices);
            }
        }

        let inputs: Vec<ParsedFile<'_>> = pkg_file_indices
            .iter()
            .map(|&idx| ParsedFile::new(&parsed_entries[idx].file, &parsed_entries[idx].ast))
            .collect();
        let est_exprs: usize = inputs.iter().map(|pf| pf.ast.expr_count()).sum();
        let mut hir = HirArena::with_capacity_hint(est_exprs * 16);
        let mut diags = VecDiagnosticSink::new();
        strict_pkg_count += 1;
        let pkg_hir_id = strict_compiler.compile_package(CompilerCompilePackageArgs {
            files: &inputs,
            pkg_id: PkgId::new(u32::try_from(strict_pkg_count).unwrap_or(u32::MAX)),
            hir: &mut hir,
            diags: &mut diags,
        });
        if diags.has_errors() {
            for d in diags.diagnostics() {
                let lc = source_map
                    .lookup_line_col(d.span.file, d.span.start)
                    .map_or_else(|| "?:?".into(), |lc| format!("{lc}"));
                let file_path = source_map
                    .get_file(d.span.file)
                    .map_or_else(|| pkg_dir.display().to_string(), |f| f.path().to_string());
                strict_failures.push(format!(
                    "[strict pkg {pkg_name} @ {}] {}:{}: {:?} {}",
                    pkg_dir.display(),
                    file_path,
                    lc,
                    d.code,
                    d.message
                ));
            }
        } else {
            let mut visitor = SanityHirVisitor {
                exprs: 0,
                fields: 0,
            };
            visitor.visit_package(&hir, pkg_hir_id);
        }
    }

    assert!(
        strict_failures.is_empty(),
        "strict multi-file package HIR compilation failures in {root} ({} failures across {strict_pkg_count} packages):\n{}",
        strict_failures.len(),
        strict_failures.join("\n")
    );
    assert!(strict_pkg_count > 0);

    // 3. Also verify standalone `cue.mod/module.cue` files compile strictly with 0 errors.
    let mut modfile_count = 0usize;
    for entry in &parsed_entries {
        if entry.path.file_name().and_then(|n| n.to_str()) == Some("module.cue")
            && entry.path.components().any(|c| c.as_os_str() == "cue.mod")
        {
            let mut hir = HirArena::with_capacity_hint(entry.ast.expr_count() * 16);
            let mut diags = VecDiagnosticSink::new();
            let _ = strict_compiler.compile_file(CompilerCompileFileArgs {
                file: &entry.file,
                ast: &entry.ast,
                pkg_id: PkgId::ROOT,
                hir: &mut hir,
                diags: &mut diags,
            });
            assert!(
                !diags.has_errors(),
                "strict module.cue compilation failed in {}: {:?}",
                entry.path.display(),
                diags.diagnostics()
            );
            modfile_count += 1;
        }
    }
    assert!(modfile_count > 0);
    eprintln!(
        "corpus {root}: {} files permissive OK ({total_fields} fields, {total_exprs} exprs), {strict_pkg_count} multi-file packages strict OK, {modfile_count} module.cue strict OK",
        files.len()
    );
}

#[test]
fn compile_rawkode_academy_corpus() {
    compile_corpus("/home/antigravity/fixtures/rawkode-academy", 239);
}

#[test]
fn compile_cuenv_corpus() {
    compile_corpus("/home/antigravity/fixtures/cuenv", 178);
}

#[test]
fn compile_intar_dev_corpus() {
    compile_corpus("/home/antigravity/fixtures/intar-dev", 15);
}
