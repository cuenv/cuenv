//! Rich source-snippet diagnostic rendering and value validation collectors.

use std::fmt;

use rscue_core::{
    BottomInfo, Diagnostic, DynSourceMap, Severity, SourceFile, Span, ValueKind, ValueView,
};
use rscue_export::ExportError;
use unicode_width::UnicodeWidthStr;

use crate::traits::DiagnosticRenderer;

/// Renders [`Diagnostic`] messages with `file:line:col`, source snippets, carets,
/// secondary spans, and notes using a [`DynSourceMap`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RichDiagnosticRenderer {
    use_color: bool,
}

struct RichDiagnosticRendererWriteSnippetArgs<'a0, 'a1, 'a2, 'a3> {
    span: Span,
    arrow: &'a0 str,
    caret_char: char,
    label: Option<&'a1 str>,
    source_map: &'a2 dyn DynSourceMap,
    out: &'a3 mut dyn fmt::Write,
}

/// The `UseColor` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UseColor {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl RichDiagnosticRenderer {
    /// Creates a plain-text [`RichDiagnosticRenderer`].
    #[must_use]
    pub const fn new() -> Self {
        Self { use_color: false }
    }

    /// Enables or disables ANSI color escapes in rendered output.
    #[must_use]
    pub const fn with_color(mut self, use_color: UseColor) -> Self {
        let use_color = matches!(use_color, UseColor::Yes);
        self.use_color = use_color;
        self
    }

    fn write_header(self, diag: &Diagnostic, out: &mut dyn fmt::Write) -> fmt::Result {
        let (color_start, label, color_end) = match (self.use_color, diag.severity) {
            (true, Severity::Error) => ("\x1b[1;31m", "error", "\x1b[0m"),
            (true, Severity::Warning) => ("\x1b[1;33m", "warning", "\x1b[0m"),
            (true, Severity::Note) => ("\x1b[1;36m", "note", "\x1b[0m"),
            (false, Severity::Error) => ("", "error", ""),
            (false, Severity::Warning) => ("", "warning", ""),
            (false, Severity::Note) => ("", "note", ""),
        };

        if let Some(code) = &diag.code {
            write!(out, "{color_start}{label}[{code}]{color_end}")?;
        } else {
            write!(out, "{color_start}{label}{color_end}")?;
        }
        if self.use_color {
            writeln!(out, "\x1b[1m: {}\x1b[0m", diag.message)
        } else {
            writeln!(out, ": {}", diag.message)
        }
    }

    fn write_snippet(
        self,
        RichDiagnosticRendererWriteSnippetArgs {
            span,
            arrow,
            caret_char,
            label,
            source_map,
            out,
        }: RichDiagnosticRendererWriteSnippetArgs<'_, '_, '_, '_>,
    ) -> fmt::Result {
        if span.is_dummy() {
            return Ok(());
        }
        let Some(file) = source_map.dyn_file(span.file) else {
            return Ok(());
        };

        let lc = file.line_col(span.start);
        let gutter_w = lc.line.to_string().len().max(2);

        if self.use_color {
            writeln!(
                out,
                "{:w$}\x1b[1;34m{arrow}\x1b[0m {}:{}:{}",
                "",
                file.path(),
                lc.line,
                lc.col,
                w = gutter_w
            )?;
        } else {
            writeln!(
                out,
                "{:w$}{arrow} {}:{}:{}",
                "",
                file.path(),
                lc.line,
                lc.col,
                w = gutter_w
            )?;
        }

        if let Some(line_text) = file.line_slice(lc.line) {
            let line_num = lc.line.to_string();
            let (prefix, marked) = split_snippet(SplitSnippetArgs {
                file,
                span,
                line: lc.line,
                line_text,
            });
            let mut column = gutter_w + 3;

            if self.use_color {
                writeln!(out, "{:w$} \x1b[1;34m|\x1b[0m", "", w = gutter_w)?;
                writeln!(out, "\x1b[1;34m{line_num:>gutter_w$} |\x1b[0m {line_text}")?;
                write!(out, "{:w$} \x1b[1;34m|\x1b[0m ", "", w = gutter_w)?;
            } else {
                writeln!(out, "{:w$} |", "", w = gutter_w)?;
                writeln!(out, "{line_num:>gutter_w$} | {line_text}")?;
                write!(out, "{:w$} | ", "", w = gutter_w)?;
            }

            // Copy tabs so the source and caret share the terminal's tab stops.
            for (index, part) in prefix.split('\t').enumerate() {
                if index > 0 {
                    out.write_char('\t')?;
                    column = next_tab_stop(column);
                }
                let width = part.width();
                write!(out, "{:width$}", "")?;
                column += width;
            }
            let mut end_column = column;
            for (index, part) in marked.split('\t').enumerate() {
                if index > 0 {
                    end_column = next_tab_stop(end_column);
                }
                end_column += part.width();
            }
            let caret_len = (end_column - column).max(1);
            if self.use_color {
                let c = if caret_char == '^' {
                    "\x1b[1;31m"
                } else {
                    "\x1b[1;34m"
                };
                out.write_str(c)?;
                for _ in 0..caret_len {
                    out.write_char(caret_char)?;
                }
                out.write_str("\x1b[0m")?;
            } else {
                for _ in 0..caret_len {
                    out.write_char(caret_char)?;
                }
            }
            if let Some(msg) = label
                && !msg.is_empty()
            {
                write!(out, " {msg}")?;
            }
            out.write_char('\n')?;
        }
        Ok(())
    }
}

fn next_tab_stop(column: usize) -> usize {
    const TAB_WIDTH: usize = 8;
    column + TAB_WIDTH - column % TAB_WIDTH
}

struct SplitSnippetArgs<'a0, 'a> {
    file: &'a0 dyn SourceFile,
    span: Span,
    line: u32,
    line_text: &'a str,
}

fn split_snippet<'a>(
    SplitSnippetArgs {
        file,
        span,
        line,
        line_text,
    }: SplitSnippetArgs<'_, 'a>,
) -> (&'a str, &'a str) {
    let Some(&line_start) = file.line_starts().get(line.saturating_sub(1) as usize) else {
        return ("", "");
    };
    let line_start = line_start as usize;
    let mut start = (span.start as usize)
        .saturating_sub(line_start)
        .min(line_text.len());
    while !line_text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (span.end as usize)
        .saturating_sub(line_start)
        .clamp(start, line_text.len());
    while !line_text.is_char_boundary(end) {
        end -= 1;
    }
    (&line_text[..start], &line_text[start..end])
}

impl DiagnosticRenderer for RichDiagnosticRenderer {
    fn render(
        &self,
        diag: &Diagnostic,
        source_map: &dyn DynSourceMap,
        out: &mut dyn fmt::Write,
    ) -> fmt::Result {
        self.write_header(diag, out)?;
        self.write_snippet(RichDiagnosticRendererWriteSnippetArgs {
            span: diag.span,
            arrow: "-->",
            caret_char: '^',
            label: None,
            source_map,
            out,
        })?;
        for sec in &diag.secondary {
            self.write_snippet(RichDiagnosticRendererWriteSnippetArgs {
                span: sec.span,
                arrow: ":::",
                caret_char: '-',
                label: sec.message.as_deref(),
                source_map,
                out,
            })?;
        }
        for note in &diag.notes {
            writeln!(out, "   = note: {note}")?;
        }
        Ok(())
    }
}

/// Converts an [`ExportError`] into a [`Diagnostic`], preserving path and span when available.
pub fn export_error_to_diagnostic(err: &ExportError) -> Diagnostic {
    let span = err.span().unwrap_or_else(Span::dummy);
    let msg = match err {
        ExportError::Bottom { path, message, .. } => format_path_message(path, message),
        _ => err.to_string(),
    };
    Diagnostic::error(span, msg)
}

/// Converts a [`BottomInfo`] at `path` into a [`Diagnostic`].
#[must_use]
pub fn bottom_info_to_diagnostic(path: &str, info: &BottomInfo<'_>) -> Diagnostic {
    let mut diag = Diagnostic::error(info.span, format_path_message(path, &info.message));
    if let Some(code) = &info.code {
        diag = diag.with_code(code.as_ref().to_string());
    }
    diag
}

fn format_path_message(path: &str, message: &str) -> String {
    if path.is_empty() {
        message.to_string()
    } else {
        format!("{path}: {message}")
    }
}

/// Collected validation errors separated into hard errors and incomplete-value errors.
#[derive(Clone, Debug, Default)]
pub struct CollectedValidation {
    /// The hard errors.
    pub hard_errors: Vec<Diagnostic>,
    /// The incomplete errors.
    pub incomplete_errors: Vec<Diagnostic>,
}

impl CollectedValidation {
    #[must_use]
    /// Returns whether clean holds.
    pub fn is_clean(&self) -> bool {
        self.hard_errors.is_empty() && self.incomplete_errors.is_empty()
    }

    #[must_use]
    /// Returns whether hard errors holds.
    pub fn has_hard_errors(&self) -> bool {
        !self.hard_errors.is_empty()
    }

    #[must_use]
    /// Returns whether incomplete errors holds.
    pub fn has_incomplete_errors(&self) -> bool {
        !self.incomplete_errors.is_empty()
    }
}

/// The `AllErrors` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllErrors {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Walks an evaluated `ValueView` collecting hard bottom errors and incomplete-value diagnostics.
pub fn collect_value_diagnostics(
    root: &dyn ValueView,
    all_errors: AllErrors,
) -> CollectedValidation {
    let all_errors = matches!(all_errors, AllErrors::Yes);
    let mut out = CollectedValidation::default();
    let mut path = Vec::new();
    let mut visited = std::collections::HashSet::new();
    collect_rec(CollectRecArgs {
        val: root,
        in_exported_data: true,
        all_errors,
        path: &mut path,
        visited: &mut visited,
        out: &mut out,
    });
    out
}

struct CollectRecArgs<'a0, 'a1, 'a2, 'a3> {
    val: &'a0 dyn ValueView,
    in_exported_data: bool,
    all_errors: bool,
    path: &'a1 mut Vec<PathSeg>,
    visited: &'a2 mut std::collections::HashSet<(usize, bool)>,
    out: &'a3 mut CollectedValidation,
}

fn collect_rec(
    CollectRecArgs {
        val,
        in_exported_data,
        all_errors,
        path,
        visited,
        out,
    }: CollectRecArgs<'_, '_, '_, '_>,
) {
    if !all_errors && !out.hard_errors.is_empty() {
        return;
    }

    match val.kind() {
        ValueKind::Bottom => {
            if let Some(info) = val.bottom_info() {
                if info.kind.is_incomplete() {
                    if in_exported_data {
                        let p = format_segments(path);
                        out.incomplete_errors
                            .push(bottom_info_to_diagnostic(&p, &info));
                    }
                } else {
                    let p = format_segments(path);
                    out.hard_errors.push(bottom_info_to_diagnostic(&p, &info));
                }
            } else {
                let p = format_segments(path);
                out.hard_errors.push(Diagnostic::error(
                    Span::dummy(),
                    format_path_message(&p, "_|_"),
                ));
            }
        }
        ValueKind::Struct => {
            let ptr = std::ptr::from_ref::<dyn ValueView>(val).cast::<()>() as usize;
            if !visited.insert((ptr, in_exported_data)) {
                return;
            }
            for i in 0..val.struct_len() {
                let Some((info, child)) = val.struct_field(i) else {
                    continue;
                };
                if info.is_optional {
                    continue;
                }
                path.push(PathSeg::Field(info.label.clone()));
                if info.is_exported_data() {
                    if info.is_required {
                        if in_exported_data {
                            let p = format_segments(path);
                            out.incomplete_errors.push(Diagnostic::error(
                                Span::dummy(),
                                format!("{p}: field is required but not present"),
                            ));
                        }
                    } else {
                        collect_rec(CollectRecArgs {
                            val: child,
                            in_exported_data,
                            all_errors,
                            path,
                            visited,
                            out,
                        });
                    }
                } else {
                    // Definitions and hidden fields must still reject hard bottom errors,
                    // while allowing incomplete types/constraints.
                    collect_rec(CollectRecArgs {
                        val: child,
                        in_exported_data: false,
                        all_errors,
                        path,
                        visited,
                        out,
                    });
                }
                path.pop();
                if !all_errors && !out.hard_errors.is_empty() {
                    return;
                }
            }
        }
        ValueKind::List => {
            let ptr = std::ptr::from_ref::<dyn ValueView>(val).cast::<()>() as usize;
            if !visited.insert((ptr, in_exported_data)) {
                return;
            }
            if in_exported_data && val.list_is_open() {
                let p = format_segments(path);
                out.incomplete_errors.push(Diagnostic::error(
                    Span::dummy(),
                    format_path_message(&p, "incomplete value: open list"),
                ));
            }
            for i in 0..val.list_len() {
                if let Some(elem) = val.list_elem(i) {
                    path.push(PathSeg::Index(i));
                    collect_rec(CollectRecArgs {
                        val: elem,
                        in_exported_data,
                        all_errors,
                        path,
                        visited,
                        out,
                    });
                    path.pop();
                    if !all_errors && !out.hard_errors.is_empty() {
                        return;
                    }
                }
            }
        }
        ValueKind::Disjunction => {
            if let Some(def) = val.default_view() {
                collect_rec(CollectRecArgs {
                    val: def,
                    in_exported_data,
                    all_errors,
                    path,
                    visited,
                    out,
                });
            } else if in_exported_data {
                let p = format_segments(path);
                out.incomplete_errors.push(Diagnostic::error(
                    Span::dummy(),
                    format_path_message(&p, "incomplete value: disjunction has no unique default"),
                ));
            }
        }
        ValueKind::Top | ValueKind::Number | ValueKind::Bound | ValueKind::Validator => {
            if in_exported_data {
                let desc = match val.kind() {
                    ValueKind::Top => "_".to_string(),
                    ValueKind::Number => "number".to_string(),
                    ValueKind::Validator => val
                        .validator()
                        .map_or_else(|| "validator".to_string(), |v| v.describe()),
                    ValueKind::Bound => "bound".to_string(),
                    _ => unreachable!(),
                };
                let p = format_segments(path);
                out.incomplete_errors.push(Diagnostic::error(
                    Span::dummy(),
                    format_path_message(&p, &format!("incomplete value {desc}")),
                ));
            }
        }
        ValueKind::Bool if val.as_bool().is_none() => {
            push_incomplete_scalar(PushIncompleteScalarArgs {
                in_exported_data,
                path,
                ty_name: "bool",
                out,
            });
        }
        ValueKind::Int if val.as_int().is_none() => {
            push_incomplete_scalar(PushIncompleteScalarArgs {
                in_exported_data,
                path,
                ty_name: "int",
                out,
            });
        }
        ValueKind::Float if val.as_float().is_none() => {
            push_incomplete_scalar(PushIncompleteScalarArgs {
                in_exported_data,
                path,
                ty_name: "float",
                out,
            });
        }
        ValueKind::String if val.as_str().is_none() => {
            push_incomplete_scalar(PushIncompleteScalarArgs {
                in_exported_data,
                path,
                ty_name: "string",
                out,
            });
        }
        ValueKind::Bytes if val.as_bytes().is_none() => {
            push_incomplete_scalar(PushIncompleteScalarArgs {
                in_exported_data,
                path,
                ty_name: "bytes",
                out,
            });
        }
        _ => {}
    }
}

struct PushIncompleteScalarArgs<'a0, 'a1, 'a2> {
    in_exported_data: bool,
    path: &'a0 [PathSeg],
    ty_name: &'a1 str,
    out: &'a2 mut CollectedValidation,
}

fn push_incomplete_scalar(
    PushIncompleteScalarArgs {
        in_exported_data,
        path,
        ty_name,
        out,
    }: PushIncompleteScalarArgs<'_, '_, '_>,
) {
    if in_exported_data {
        let p = format_segments(path);
        out.incomplete_errors.push(Diagnostic::error(
            Span::dummy(),
            format_path_message(&p, &format!("incomplete value {ty_name}")),
        ));
    }
}

enum PathSeg {
    Field(String),
    Index(usize),
}

#[expect(
    clippy::branches_sharing_code,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn format_segments(segs: &[PathSeg]) -> String {
    let mut out = String::new();
    for seg in segs {
        match seg {
            PathSeg::Field(name) => {
                if is_plain_ident(name) {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(name);
                } else {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push('"');
                    for ch in name.chars() {
                        match ch {
                            '"' => out.push_str("\\\""),
                            '\\' => out.push_str("\\\\"),
                            c => out.push(c),
                        }
                    }
                    out.push('"');
                }
            }
            PathSeg::Index(idx) => {
                use std::fmt::Write;
                let _ = write!(out, "[{idx}]");
            }
        }
    }
    out
}

fn is_plain_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '$' || first == '_' || first == '#')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rscue_core::value::Optional;
    use rscue_core::{
        BottomKind, DisjunctionVariant, FieldInfo, InMemorySourceMap, MaterializedList,
        MaterializedStruct, MaterializedValue, SourceMap,
    };

    #[test]
    fn rich_diagnostic_renderer_renders_line_col_utf8_and_secondary() {
        let mut sm = InMemorySourceMap::new();
        let src = "package demo\nname: \"héllo\"\ncount: 1 & 2\n";
        let fid = sm.add_file("demo.cue", src);

        let one_start = u32::try_from(src.find('1').unwrap()).unwrap_or(u32::MAX);
        let two_start = u32::try_from(src.find('2').unwrap()).unwrap_or(u32::MAX);

        let diag = Diagnostic::error(
            Span::new(fid, two_start, two_start + 1),
            "conflicting values 2 and 1",
        )
        .with_code("E002")
        .with_secondary(Span::new(fid, one_start, one_start + 1), "first value here")
        .with_note("ints 1 and 2 cannot unify");

        let renderer = RichDiagnosticRenderer::new();
        let mut out = String::new();
        renderer.render(&diag, &sm, &mut out).unwrap();

        assert!(out.contains("error[E002]: conflicting values 2 and 1\n"));
        assert!(out.contains("--> demo.cue:3:12\n"));
        assert!(out.contains(" 3 | count: 1 & 2\n"));
        assert!(out.contains("   |            ^\n"));
        assert!(out.contains("::: demo.cue:3:8\n"));
        assert!(out.contains("   |        - first value here\n"));
        assert!(out.contains("   = note: ints 1 and 2 cannot unify\n"));

        // A multibyte character with display width one occupies one column
        let llo_start = u32::try_from(src.find("llo").unwrap()).unwrap_or(u32::MAX);
        let utf8_diag =
            Diagnostic::warning(Span::new(fid, llo_start, llo_start + 3), "check spelling");
        let mut out2 = String::new();
        renderer.render(&utf8_diag, &sm, &mut out2).unwrap();
        assert!(out2.contains("warning: check spelling\n"));
        assert!(out2.contains("--> demo.cue:2:10\n"));
        assert!(out2.contains(" 2 | name: \"héllo\"\n"));
        assert!(out2.contains("   |          ^^^\n"));

        // Dummy span renders cleanly without snippet
        let dummy_diag = Diagnostic::error(Span::dummy(), "missing package");
        let mut out3 = String::new();
        renderer.render(&dummy_diag, &sm, &mut out3).unwrap();
        assert_eq!(out3, "error: missing package\n");
    }

    #[test]
    fn diagnostic_carets_use_terminal_columns() {
        for (source, prefix, marked, column, carets) in [
            ("abc", "a", "bc", 2, " ^^"),
            ("a\tbc", "a\t", "b", 3, " \t^"),
            ("a\tbc", "a", "\tb", 2, " ^^^"),
            ("漢字x", "漢", "字", 2, "  ^^"),
            ("e\u{301}x", "e\u{301}", "x", 3, " ^"),
            ("xe\u{301}", "x", "e\u{301}", 2, " ^"),
        ] {
            let mut sm = InMemorySourceMap::new();
            let file = sm.add_file("sample.cue", source);
            let span = Span::new(
                file,
                u32::try_from(prefix.len()).unwrap_or(u32::MAX),
                u32::try_from(prefix.len() + marked.len()).unwrap_or(u32::MAX),
            );
            let mut out = String::new();
            RichDiagnosticRenderer::new()
                .render(&Diagnostic::error(span, "test"), &sm, &mut out)
                .unwrap();
            assert_eq!(
                out,
                format!(
                    "error: test\n  --> sample.cue:1:{column}\n   |\n 1 | {source}\n   | {carets}\n"
                )
            );
        }
    }

    #[test]
    fn collect_value_diagnostics_separates_hard_and_incomplete() {
        let val = MaterializedValue::Struct(
            MaterializedStruct::new()
                .with_field("ok", MaterializedValue::int(1))
                .with_field("inc", MaterializedValue::String(None))
                .with_field(
                    "def_ok",
                    MaterializedValue::disjunction(vec![
                        DisjunctionVariant {
                            is_default: true,
                            value: MaterializedValue::string("prod"),
                        },
                        DisjunctionVariant {
                            is_default: false,
                            value: MaterializedValue::String(None),
                        },
                    ]),
                )
                .with_field_info(
                    FieldInfo::definition("#Schema"),
                    MaterializedValue::Struct(
                        MaterializedStruct::new()
                            .with_field("tmpl", MaterializedValue::Int(None))
                            .with_field(
                                "bad",
                                MaterializedValue::bottom(BottomKind::Conflict, "conflict"),
                            ),
                    ),
                )
                .with_field_info(
                    FieldInfo::regular("opt").optional(Optional::Yes),
                    MaterializedValue::bottom(BottomKind::Conflict, "ignored optional"),
                )
                .with_field(
                    "items",
                    MaterializedValue::List(MaterializedList::open(
                        vec![MaterializedValue::int(1)],
                        None,
                    )),
                ),
        );

        let collected = collect_value_diagnostics(&val, AllErrors::Yes);
        assert_eq!(collected.hard_errors.len(), 1);
        assert!(
            collected.hard_errors[0]
                .message
                .contains("#Schema.bad: conflict")
        );
        assert_eq!(collected.incomplete_errors.len(), 2);
        assert!(
            collected
                .incomplete_errors
                .iter()
                .any(|d| d.message.contains("inc: incomplete value string"))
        );
        assert!(
            collected
                .incomplete_errors
                .iter()
                .any(|d| d.message.contains("items: incomplete value: open list"))
        );
    }
}
