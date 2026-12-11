use std::path::{Path, PathBuf};

use rescue_core::{DiagnosticSink, FileId, InMemorySourceMap, SourceFile, SourceMap, VecDiagnosticSink};
use rescue_syntax::visit::AstVisitor;
use rescue_syntax::{AstArena, CueParser, ExprId, FieldId, File, Parser};

struct SanityVisitor {
    exprs: usize,
    fields: usize,
    decls: usize,
}

impl AstVisitor for SanityVisitor {
    fn visit_expr(&mut self, arena: &AstArena, expr_id: ExprId) {
        self.exprs += 1;
        rescue_syntax::visit::walk_expr(self, arena, expr_id);
    }

    fn visit_field(&mut self, arena: &AstArena, field_id: FieldId) {
        self.fields += 1;
        rescue_syntax::visit::walk_field(self, arena, field_id);
    }

    fn visit_decl(&mut self, arena: &AstArena, decl_id: rescue_syntax::DeclId) {
        self.decls += 1;
        rescue_syntax::visit::walk_decl(self, arena, decl_id);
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

fn parse_corpus(root: &str, expected_count: usize) {
    let root_path = Path::new(root);
    assert!(
        root_path.exists(),
        "fixture corpus missing at {}",
        root_path.display()
    );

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
    let mut failures = Vec::new();
    let mut total_exprs = 0usize;
    let mut total_fields = 0usize;

    for path in &files {
        let src = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let file_id: FileId = source_map.add_file(path.display().to_string(), src);
        let src_ref = source_map.get_file(file_id).unwrap();

        let mut arena = AstArena::with_source_hint(src_ref.source().len());
        let mut diags = VecDiagnosticSink::new();
        let ast: File = parser.parse_file(file_id, src_ref.source(), &mut arena, &mut diags);

        if diags.has_errors() {
            for d in diags.diagnostics() {
                let lc = source_map
                    .lookup_line_col(d.span.file, d.span.start)
                    .map(|lc| format!("{lc}"))
                    .unwrap_or_else(|| "?:?".into());
                failures.push(format!("{}:{}: {}", path.display(), lc, d.message));
            }
        } else {
            let mut visitor = SanityVisitor {
                exprs: 0,
                fields: 0,
                decls: 0,
            };
            visitor.visit_file(&arena, &ast);
            total_exprs += visitor.exprs;
            total_fields += visitor.fields;
        }
    }

    assert!(
        failures.is_empty(),
        "parse failures in {root} ({} failures across {expected_count} files):\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(total_fields > 0 || total_exprs > 0);
}

#[test]
fn parse_rawkode_academy_corpus() {
    parse_corpus("/home/antigravity/fixtures/rawkode-academy", 239);
}

#[test]
fn parse_cuenv_corpus() {
    parse_corpus("/home/antigravity/fixtures/cuenv", 178);
}

#[test]
fn parse_intar_dev_corpus() {
    parse_corpus("/home/antigravity/fixtures/intar-dev", 15);
}
