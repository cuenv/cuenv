//! The errors of a failed instance reduced to what is safe to show.
//!
//! The message of a CUE error can carry the keys and values of the
//! configuration, so a failed instance reports only a kind and a position,
//! plus the import path an unresolved import names. Unresolved imports come
//! from the loader's typed error; a file that does not parse is found by
//! parsing it again.

use std::path::Path;

use rscue_core::{FileId, Severity, VecDiagnosticSink};
use rscue_loader::LoaderError;

use super::directories::is_loadable_cue_file;
use super::render::relative_file;
use crate::error::{Diagnostic, DiagnosticKind};

/// The safe diagnostics of a load failure of the instance in `directory`.
pub(super) fn of_load_failure(
    error: &LoaderError,
    directory: &Path,
    module_root: &Path,
) -> Vec<Diagnostic> {
    if let LoaderError::ImportDiagnostic { positions, .. } = error {
        return positions
            .last()
            .and_then(|(file, line, column)| import_at(file, (*line, *column), module_root))
            .into_iter()
            .collect();
    }
    of_files(directory, module_root)
}

/// Where each file of `directory` that does not parse first goes wrong.
pub(super) fn of_files(directory: &Path, module_root: &Path) -> Vec<Diagnostic> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|entry| is_loadable_cue_file(&entry.file_name()))
        .map(|entry| entry.path())
        .collect();
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut sink = VecDiagnosticSink::new();
        let _ = rscue_parser::parse_file(FileId::new(0), &text, &mut sink);
        let first = sink
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.severity == Severity::Error);
        if let Some(first) = first {
            let (line, column) = line_and_column(&text, first.span.start as usize);
            found.push(Diagnostic {
                kind: DiagnosticKind::Syntax,
                file: relative_file(&path.to_string_lossy(), module_root),
                line,
                column,
                import_path: None,
            });
        }
    }
    found
}

/// The import written on `line` of `file`: the loader names the position of
/// the import, and the path is read from the user's file rather than from the
/// text of the error.
fn import_at(file: &Path, (line, column): (u32, u32), module_root: &Path) -> Option<Diagnostic> {
    let text = std::fs::read_to_string(file).ok()?;
    let written = text
        .lines()
        .nth(usize::try_from(line).ok()?.checked_sub(1)?)?;
    let start = written.find('"')? + 1;
    let length = written.get(start..)?.find('"')?;
    let path = written.get(start..start + length)?;
    Some(Diagnostic {
        kind: DiagnosticKind::Import,
        file: relative_file(&file.to_string_lossy(), module_root),
        line: usize::try_from(line).ok()?,
        column: usize::try_from(column).ok()?,
        import_path: Some(path.to_owned()),
    })
}

/// One-based line and byte column of `offset` in `text`.
fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset.min(text.len())).unwrap_or(text);
    let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
    let column = before.len() - before.rfind('\n').map_or(0, |index| index + 1) + 1;
    (line, column)
}
