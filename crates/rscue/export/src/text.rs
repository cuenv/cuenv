//! Plain concrete string exporter (`--out text`).

use rscue_core::{ValueKind, ValueView};

use crate::common::{bottom_error, incomplete_error, resolve_concrete_view};
use crate::error::{ExportError, format_path};
use crate::format::Exporter;
use crate::options::TextOptions;
use crate::writer::FormatWriter;

/// Exports a top-level concrete CUE `string` value as unquoted text (`--out text`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextExporter {
    options: TextOptions,
}

impl TextExporter {
    /// Creates a [`TextExporter`] with the specified [`TextOptions`].
    #[inline]
    #[must_use]
    pub const fn new(options: TextOptions) -> Self {
        Self { options }
    }

    /// Creates a raw [`TextExporter`] that emits string bytes without appending `\n`.
    #[inline]
    #[must_use]
    pub const fn verbatim() -> Self {
        Self::new(TextOptions::verbatim())
    }

    fn write_resolved_text<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        match value.kind() {
            ValueKind::String => match value.as_str() {
                Some(s) => {
                    writer.write_str(s)?;
                    if self.options.trailing_newline {
                        writer.write_byte(b'\n')?;
                    }
                    Ok(())
                }
                None => Err(incomplete_error(value, None)),
            },
            ValueKind::Bottom => Err(bottom_error(value, None)),
            other => Err(ExportError::InvalidTextType {
                path: String::new(),
                actual: other,
            }),
        }
    }
}

impl Exporter for TextExporter {
    type Options = TextOptions;

    #[inline]
    fn options(&self) -> &Self::Options {
        &self.options
    }

    fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        match value.kind() {
            ValueKind::Bottom => Err(bottom_error(value, None)),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) => {
                    let resolved = resolve_concrete_view(def, None)?;
                    self.write_resolved_text(resolved, writer)
                }
                None => Err(ExportError::AmbiguousDisjunction {
                    path: format_path(None),
                }),
            },
            _ => self.write_resolved_text(value, writer),
        }
    }
}
