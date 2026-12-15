//! Core `Exporter` static-dispatch trait and `DynExporter` / `AnyExporter` CLI dispatch.

use rscue_core::ValueView;

use crate::cue::CueExporter;
use crate::error::ExportError;
use crate::json::JsonExporter;
use crate::options::{
    CueOptions, ExportFormat, ExportOptions, JsonOptions, TextOptions, YamlOptions,
};
use crate::text::TextExporter;
use crate::writer::FormatWriter;
use crate::yaml::YamlExporter;

/// Static-dispatch exporter trait for zero-unnecessary-allocation hot encoding paths.
///
/// For cold CLI format selection, use [`DynExporter`] (`&dyn DynExporter`),
/// [`AnyExporter`], or [`ExportFormat::into_boxed_exporter`].
pub trait Exporter: Send + Sync {
    /// Concrete option type associated with this exporter.
    type Options: ExportOptions;

    /// Returns the output format produced by this exporter.
    #[inline]
    fn format(&self) -> ExportFormat {
        self.options().format()
    }

    /// Returns a reference to the active export options.
    fn options(&self) -> &Self::Options;

    /// Encodes `value` directly into `writer` using static dispatch for both `V` and `W`.
    ///
    /// # Errors
    ///
    /// Returns an error if export to fails.
    fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized;

    /// Encodes `value` directly into a newly allocated byte buffer.
    ///
    /// # Errors
    ///
    /// Returns an error if export to vec fails.
    #[inline]
    fn export_to_vec<V>(&self, value: &V) -> Result<Vec<u8>, ExportError>
    where
        V: ValueView + ?Sized,
    {
        let mut buf = Vec::with_capacity(256);
        self.export_to(value, &mut buf)?;
        Ok(buf)
    }

    /// Encodes `value` directly into a `String` without an intermediate `Vec<u8>` validation pass.
    ///
    /// # Errors
    ///
    /// Returns an error if export to string fails.
    #[inline]
    fn export_to_string<V>(&self, value: &V) -> Result<String, ExportError>
    where
        V: ValueView + ?Sized,
    {
        let mut buf = String::with_capacity(256);
        self.export_to(value, &mut buf)?;
        Ok(buf)
    }
}

/// Object-safe cold-boundary exporter trait for CLI/runtime format selection.
///
/// Automatically implemented for every [`Exporter`].
pub trait DynExporter: Send + Sync {
    /// Returns the output format produced by this exporter.
    fn format(&self) -> ExportFormat;

    /// Encodes `value` into `writer`.
    ///
    /// # Errors
    ///
    /// Returns an error if export dyn fails.
    fn export_dyn(
        &self,
        value: &dyn ValueView,
        writer: &mut dyn FormatWriter,
    ) -> Result<(), ExportError>;

    /// Encodes `value` into a `Vec<u8>`.
    ///
    /// # Errors
    ///
    /// Returns an error if export dyn to vec fails.
    fn export_dyn_to_vec(&self, value: &dyn ValueView) -> Result<Vec<u8>, ExportError>;

    /// Encodes `value` into a `String`.
    ///
    /// # Errors
    ///
    /// Returns an error if export dyn to string fails.
    fn export_dyn_to_string(&self, value: &dyn ValueView) -> Result<String, ExportError>;
}

impl<E: Exporter> DynExporter for E {
    #[inline]
    fn format(&self) -> ExportFormat {
        Exporter::format(self)
    }

    #[inline]
    fn export_dyn(
        &self,
        value: &dyn ValueView,
        writer: &mut dyn FormatWriter,
    ) -> Result<(), ExportError> {
        self.export_to(value, writer)
    }

    #[inline]
    fn export_dyn_to_vec(&self, value: &dyn ValueView) -> Result<Vec<u8>, ExportError> {
        self.export_to_vec(value)
    }

    #[inline]
    fn export_dyn_to_string(&self, value: &dyn ValueView) -> Result<String, ExportError> {
        self.export_to_string(value)
    }
}

/// Enum-dispatched wrapper holding any configured concrete exporter without heap boxing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnyExporter {
    /// The json variant.
    Json(JsonExporter),
    /// The yaml variant.
    Yaml(YamlExporter),
    /// The cue variant.
    Cue(CueExporter),
    /// The text variant.
    Text(TextExporter),
}

impl AnyExporter {
    /// Constructs an [`AnyExporter`] with default options for `format`.
    #[inline]
    #[must_use]
    pub const fn from_format(format: ExportFormat) -> Self {
        match format {
            ExportFormat::Json => Self::Json(JsonExporter::new(JsonOptions::pretty())),
            ExportFormat::Yaml => Self::Yaml(YamlExporter::new(YamlOptions::new())),
            ExportFormat::Cue => Self::Cue(CueExporter::new(CueOptions::eval())),
            ExportFormat::Text => Self::Text(TextExporter::new(TextOptions::new())),
        }
    }

    /// Returns the target [`ExportFormat`].
    #[inline]
    #[must_use]
    pub const fn format(&self) -> ExportFormat {
        match self {
            Self::Json(_) => ExportFormat::Json,
            Self::Yaml(_) => ExportFormat::Yaml,
            Self::Cue(_) => ExportFormat::Cue,
            Self::Text(_) => ExportFormat::Text,
        }
    }

    /// Exports `value` into `writer`, keeping `V` and `W` statically dispatched inside each branch.
    ///
    /// # Errors
    ///
    /// Returns an error if export to fails.
    #[inline]
    pub fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        match self {
            Self::Json(e) => e.export_to(value, writer),
            Self::Yaml(e) => e.export_to(value, writer),
            Self::Cue(e) => e.export_to(value, writer),
            Self::Text(e) => e.export_to(value, writer),
        }
    }

    /// Exports `value` into a `Vec<u8>`.
    ///
    /// # Errors
    ///
    /// Returns an error if export to vec fails.
    #[inline]
    pub fn export_to_vec<V>(&self, value: &V) -> Result<Vec<u8>, ExportError>
    where
        V: ValueView + ?Sized,
    {
        let mut buf = Vec::with_capacity(256);
        self.export_to(value, &mut buf)?;
        Ok(buf)
    }

    /// Exports `value` into a `String`.
    ///
    /// # Errors
    ///
    /// Returns an error if export to string fails.
    #[inline]
    pub fn export_to_string<V>(&self, value: &V) -> Result<String, ExportError>
    where
        V: ValueView + ?Sized,
    {
        let mut buf = String::with_capacity(256);
        self.export_to(value, &mut buf)?;
        Ok(buf)
    }
}

impl From<JsonExporter> for AnyExporter {
    #[inline]
    fn from(v: JsonExporter) -> Self {
        Self::Json(v)
    }
}

impl From<YamlExporter> for AnyExporter {
    #[inline]
    fn from(v: YamlExporter) -> Self {
        Self::Yaml(v)
    }
}

impl From<CueExporter> for AnyExporter {
    #[inline]
    fn from(v: CueExporter) -> Self {
        Self::Cue(v)
    }
}

impl From<TextExporter> for AnyExporter {
    #[inline]
    fn from(v: TextExporter) -> Self {
        Self::Text(v)
    }
}

impl DynExporter for AnyExporter {
    #[inline]
    fn format(&self) -> ExportFormat {
        Self::format(self)
    }

    #[inline]
    fn export_dyn(
        &self,
        value: &dyn ValueView,
        writer: &mut dyn FormatWriter,
    ) -> Result<(), ExportError> {
        self.export_to(value, writer)
    }

    #[inline]
    fn export_dyn_to_vec(&self, value: &dyn ValueView) -> Result<Vec<u8>, ExportError> {
        self.export_to_vec(value)
    }

    #[inline]
    fn export_dyn_to_string(&self, value: &dyn ValueView) -> Result<String, ExportError> {
        self.export_to_string(value)
    }
}

impl ExportFormat {
    /// Builds a boxed [`DynExporter`] with default options for this format.
    #[inline]
    #[must_use]
    pub fn into_boxed_exporter(self) -> Box<dyn DynExporter> {
        match self {
            Self::Json => Box::new(JsonExporter::default()),
            Self::Yaml => Box::new(YamlExporter::default()),
            Self::Cue => Box::new(CueExporter::default()),
            Self::Text => Box::new(TextExporter::default()),
        }
    }

    /// Builds a stack-allocated [`AnyExporter`] dispatch wrapper with default options.
    #[inline]
    #[must_use]
    pub const fn into_exporter(self) -> AnyExporter {
        AnyExporter::from_format(self)
    }
}
