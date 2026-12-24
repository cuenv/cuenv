//! High-performance, trait-first exporters for evaluated CUE values.
//!
//! Supported output formats (matching official Go `cue export` / `cue eval` semantics):
//! - [`JsonExporter`] (`--out json`): custom zero-tree byte-buffer JSON writer with
//!   arbitrary-precision integers/floats, base64 `bytes`, disjunction default resolution,
//!   and optional Go-style HTML escaping.
//! - [`YamlExporter`] (`--out yaml`): native YAML 1.2 writer with literal block scalars,
//!   ambiguous scalar/key quoting, and `!!binary` base64 `bytes`.
//! - [`CueExporter`] (`cue eval` / `--out cue`): canonical CUE writer supporting both
//!   concrete values and symbolic schemas (bounds, disjunctions, defaults, validators,
//!   open/closed lists, pattern constraints, definitions, hidden/optional/required fields,
//!   and attributes).
//! - [`TextExporter`] (`--out text`): exports top-level concrete string values as raw text.
//!
//! Hot encoding paths use static dispatch (`<V: ValueView + ?Sized, W: FormatWriter + ?Sized>`)
//! while [`DynExporter`], [`AnyExporter`], and [`ExportFormat`] provide clean cold-boundary
//! dispatch for CLI format selection.

pub mod common;
pub mod cue;
pub mod error;
pub mod format;
pub mod json;
pub mod options;
pub mod text;
pub mod writer;
pub mod yaml;

pub use rscue_core;

pub use cue::CueExporter;
pub use error::ExportError;
pub use format::{AnyExporter, DynExporter, Exporter};
pub use json::JsonExporter;
pub use options::{
    CueOptions, ElidedLists, ExportFormat, ExportOptions, JsonOptions, Lenient, TextOptions,
    YamlOptions,
};
pub use text::TextExporter;
pub use writer::{FmtFormatWriter, FormatWriter, IoFormatWriter};
pub use yaml::YamlExporter;

use rscue_core::ValueView;

/// Exports `value` as pretty-printed JSON (`cue export --out json` defaults).
///
/// # Errors
///
/// Returns an error if export json fails.
#[inline]
pub fn export_json<V: ValueView + ?Sized>(value: &V) -> Result<String, ExportError> {
    JsonExporter::default().export_to_string(value)
}

/// Exports `value` as JSON with custom [`JsonOptions`].
///
/// # Errors
///
/// Returns an error if export json with fails.
#[inline]
pub fn export_json_with<V: ValueView + ?Sized>(
    value: &V,
    options: JsonOptions,
) -> Result<String, ExportError> {
    JsonExporter::new(options).export_to_string(value)
}

/// Exports `value` as YAML 1.2 (`cue export --out yaml` defaults).
///
/// # Errors
///
/// Returns an error if export yaml fails.
#[inline]
pub fn export_yaml<V: ValueView + ?Sized>(value: &V) -> Result<String, ExportError> {
    YamlExporter::default().export_to_string(value)
}

/// Exports `value` as YAML 1.2 with custom [`YamlOptions`].
///
/// # Errors
///
/// Returns an error if export yaml with fails.
#[inline]
pub fn export_yaml_with<V: ValueView + ?Sized>(
    value: &V,
    options: YamlOptions,
) -> Result<String, ExportError> {
    YamlExporter::new(options).export_to_string(value)
}

/// Exports `value` as canonical CUE (`cue eval` defaults).
///
/// # Errors
///
/// Returns an error if export cue fails.
#[inline]
pub fn export_cue<V: ValueView + ?Sized>(value: &V) -> Result<String, ExportError> {
    CueExporter::default().export_to_string(value)
}

/// Exports `value` as canonical CUE with custom [`CueOptions`].
///
/// # Errors
///
/// Returns an error if export cue with fails.
#[inline]
pub fn export_cue_with<V: ValueView + ?Sized>(
    value: &V,
    options: CueOptions,
) -> Result<String, ExportError> {
    CueExporter::new(options).export_to_string(value)
}

/// Exports a top-level concrete string `value` as plain text (`cue export --out text` defaults).
///
/// # Errors
///
/// Returns an error if export text fails.
#[inline]
pub fn export_text<V: ValueView + ?Sized>(value: &V) -> Result<String, ExportError> {
    TextExporter::default().export_to_string(value)
}

/// Exports a top-level concrete string `value` with custom [`TextOptions`].
///
/// # Errors
///
/// Returns an error if export text with fails.
#[inline]
pub fn export_text_with<V: ValueView + ?Sized>(
    value: &V,
    options: TextOptions,
) -> Result<String, ExportError> {
    TextExporter::new(options).export_to_string(value)
}

/// Exports `value` using runtime-selected [`ExportFormat`] default options.
///
/// # Errors
///
/// Returns an error if export with format fails.
#[inline]
pub fn export_with_format<V: ValueView + ?Sized>(
    format: ExportFormat,
    value: &V,
) -> Result<String, ExportError> {
    AnyExporter::from_format(format).export_to_string(value)
}
