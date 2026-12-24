//! Export output formats and configuration options.

use std::fmt;
use std::str::FromStr;

use rscue_core::{ValueKind, ValueView};
use serde::{Deserialize, Serialize};

use crate::error::ExportError;

/// Supported output formats for exporting evaluated CUE values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// JSON (`--out json`).
    Json,
    /// YAML 1.2 (`--out yaml`).
    Yaml,
    /// Canonical CUE (`cue eval` / `--out cue`).
    Cue,
    /// Plain concrete text (`--out text`).
    Text,
}

impl ExportFormat {
    /// Returns the canonical lowercase CLI name for this format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Cue => "cue",
            Self::Text => "text",
        }
    }

    /// Returns `true` if this format requires concrete data values by default.
    #[inline]
    #[must_use]
    pub const fn requires_concrete(self) -> bool {
        matches!(self, Self::Json | Self::Yaml | Self::Text)
    }
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ExportFormat {
    type Err = ExportError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("json") {
            Ok(Self::Json)
        } else if s.eq_ignore_ascii_case("yaml") || s.eq_ignore_ascii_case("yml") {
            Ok(Self::Yaml)
        } else if s.eq_ignore_ascii_case("cue") {
            Ok(Self::Cue)
        } else if s.eq_ignore_ascii_case("text") || s.eq_ignore_ascii_case("txt") {
            Ok(Self::Text)
        } else {
            Err(ExportError::InvalidFormat(s.to_string()))
        }
    }
}

/// Common trait implemented by all format-specific export option structs.
pub trait ExportOptions: Clone + fmt::Debug + Default + Send + Sync {
    /// Returns the [`ExportFormat`] associated with these options.
    fn format(&self) -> ExportFormat;

    /// Returns `true` if the output ends with a trailing newline `\n`.
    fn trailing_newline(&self) -> bool;
}

/// Configuration options for [`JsonExporter`](crate::json::JsonExporter).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct JsonOptions {
    /// Number of spaces per indentation level when `pretty` is enabled (default: `4`).
    pub indent: usize,
    /// Emit multi-line indented JSON instead of compact single-line JSON (default: `true`).
    pub pretty: bool,
    /// Escape `<`, `>`, `&`, `\u2028`, `\u2029` as `\uXXXX` matching Go `json.Marshal` (default: `false`).
    pub escape_html: bool,
    /// Append a trailing newline `\n` after the root value (default: `true`).
    pub trailing_newline: bool,
    /// Emit `null` instead of failing on incomplete, required, ambiguous-disjunction,
    /// or cycle/incomplete-bottom values, and cap cyclic nesting at depth 256 (default: `false`).
    #[serde(default)]
    pub lenient: bool,
    /// Write the struct elements of one named list field as their identity only
    /// (default: none). See [`ElidedLists`].
    #[serde(skip)]
    pub elided_lists: Option<ElidedLists>,
}

/// Lists whose elements name a shared definition instead of repeating it.
///
/// When a struct is an element of a list that is the value of a field called
/// `list_field`, and it has a field `identity_field` that is a struct with a
/// non-empty string `name`, the element is written as
/// `{"<identity_field>": <that field>}` and nothing else. Every other element
/// is written whole.
///
/// A list of references to definitions that themselves hold such lists
/// (`dependsOn: [a, b]` where `a` and `b` each depend on the layer before)
/// writes each definition once for every path that reaches it, so the output
/// doubles with each layer. This keeps what names the element, which is all
/// a reader of the list needs, and the definition itself is written where it
/// is declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElidedLists {
    /// Label of the list field (`dependsOn`).
    pub list_field: &'static str,
    /// Label of the field that identifies an element (`cuenvRef`).
    pub identity_field: &'static str,
}

impl ElidedLists {
    /// The identity of a list element that names a shared definition: its
    /// `identity_field` when that is a struct with a non-empty string `name`.
    /// `None` for an element that is written whole.
    #[must_use]
    pub fn identity<'v>(&self, element: &'v dyn ValueView) -> Option<&'v dyn ValueView> {
        if element.kind() != ValueKind::Struct {
            return None;
        }
        (0..element.struct_len()).find_map(|index| {
            let (info, field) = element.struct_field(index)?;
            if !info.is_exported_data() || info.label != self.identity_field {
                return None;
            }
            let field = field.default_view().unwrap_or(field);
            let name = field.lookup_field("name")?;
            let named = name.default_view().unwrap_or(name).as_str()?;
            (field.kind() == ValueKind::Struct && !named.is_empty()).then_some(field)
        })
    }
}

/// The `EscapeHtml` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeHtml {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Lenient` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lenient {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Pretty` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pretty {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `TrailingNewline` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailingNewline {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl JsonOptions {
    /// Default `cue export --out json` style (4-space indent, trailing newline, no HTML escape).
    #[inline]
    #[must_use]
    pub const fn pretty() -> Self {
        Self {
            indent: 4,
            pretty: true,
            escape_html: false,
            trailing_newline: true,
            lenient: false,
            elided_lists: None,
        }
    }

    /// Compact single-line JSON without trailing newline.
    #[inline]
    #[must_use]
    pub const fn compact() -> Self {
        Self {
            indent: 0,
            pretty: false,
            escape_html: false,
            trailing_newline: false,
            lenient: false,
            elided_lists: None,
        }
    }

    /// Sets the number of spaces per indentation level (enables `pretty` if `indent > 0`).
    #[inline]
    #[must_use]
    pub const fn with_indent(mut self, indent: usize) -> Self {
        self.indent = indent;
        self.pretty = indent > 0;
        self
    }

    /// Enables or disables pretty-printed indentation.
    #[inline]
    #[must_use]
    pub const fn with_pretty(mut self, pretty: Pretty) -> Self {
        let pretty = matches!(pretty, Pretty::Yes);
        self.pretty = pretty;
        self
    }

    /// Enables or disables Go-style HTML escaping (`<`, `>`, `&`, `\u2028`, `\u2029`).
    #[inline]
    #[must_use]
    pub const fn with_escape_html(mut self, escape_html: EscapeHtml) -> Self {
        let escape_html = matches!(escape_html, EscapeHtml::Yes);
        self.escape_html = escape_html;
        self
    }

    /// Enables or disables the trailing newline `\n`.
    #[inline]
    #[must_use]
    pub const fn with_trailing_newline(mut self, trailing_newline: TrailingNewline) -> Self {
        let trailing_newline = matches!(trailing_newline, TrailingNewline::Yes);
        self.trailing_newline = trailing_newline;
        self
    }

    /// Writes the elements of one list field as their identity (see [`ElidedLists`]).
    #[inline]
    #[must_use]
    pub const fn with_elided_lists(mut self, elided_lists: ElidedLists) -> Self {
        self.elided_lists = Some(elided_lists);
        self
    }

    /// Enables or disables lenient mode (`null` for incomplete values and cycles).
    #[inline]
    #[must_use]
    pub const fn with_lenient(mut self, lenient: Lenient) -> Self {
        let lenient = matches!(lenient, Lenient::Yes);
        self.lenient = lenient;
        self
    }
}

impl Default for JsonOptions {
    #[inline]
    fn default() -> Self {
        Self::pretty()
    }
}

impl ExportOptions for JsonOptions {
    #[inline]
    fn format(&self) -> ExportFormat {
        ExportFormat::Json
    }

    #[inline]
    fn trailing_newline(&self) -> bool {
        self.trailing_newline
    }
}

/// Configuration options for [`YamlExporter`](crate::yaml::YamlExporter).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct YamlOptions {
    /// Spaces per indentation level (default: `2`, matching `cue export --out yaml`).
    pub indent: usize,
    /// Append a trailing newline `\n` after the root document (default: `true`).
    pub trailing_newline: bool,
    /// Prefix output with a `---\n` document start marker (default: `false`).
    pub document_start: bool,
    /// Indent sequence `-` items under their parent mapping key (default: `true`).
    pub indent_sequences: bool,
}

/// The `DocumentStart` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentStart {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `IndentSequences` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentSequences {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl YamlOptions {
    /// Creates default YAML options matching `cue export --out yaml` (2-space indent).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            indent: 2,
            trailing_newline: true,
            document_start: false,
            indent_sequences: true,
        }
    }

    /// Sets spaces per indentation level (clamped to at least 1).
    #[inline]
    #[must_use]
    pub const fn with_indent(mut self, indent: usize) -> Self {
        self.indent = if indent == 0 { 1 } else { indent };
        self
    }

    /// Enables or disables the trailing newline `\n`.
    #[inline]
    #[must_use]
    pub const fn with_trailing_newline(mut self, trailing_newline: TrailingNewline) -> Self {
        let trailing_newline = matches!(trailing_newline, TrailingNewline::Yes);
        self.trailing_newline = trailing_newline;
        self
    }

    /// Enables or disables the `---\n` document start marker.
    #[inline]
    #[must_use]
    pub const fn with_document_start(mut self, document_start: DocumentStart) -> Self {
        let document_start = matches!(document_start, DocumentStart::Yes);
        self.document_start = document_start;
        self
    }

    /// Controls whether sequence items under a map key are indented relative to the key.
    #[inline]
    #[must_use]
    pub const fn with_indent_sequences(mut self, indent_sequences: IndentSequences) -> Self {
        let indent_sequences = matches!(indent_sequences, IndentSequences::Yes);
        self.indent_sequences = indent_sequences;
        self
    }
}

impl Default for YamlOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ExportOptions for YamlOptions {
    #[inline]
    fn format(&self) -> ExportFormat {
        ExportFormat::Yaml
    }

    #[inline]
    fn trailing_newline(&self) -> bool {
        self.trailing_newline
    }
}

/// Configuration options for [`CueExporter`](crate::cue::CueExporter).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct CueOptions {
    /// Include definitions (`#Def`) in struct output (default: `true` for `cue eval`).
    pub include_definitions: bool,
    /// Include package-hidden fields (`_hidden`, `_#hiddenDef`) (`-H` / `--all`, default: `false`).
    pub include_hidden: bool,
    /// Include optional fields (`foo?`) (`-O` / `--all`, default: `false`).
    pub include_optional: bool,
    /// Include field and struct attributes (`@attr(...)`) (`-A`, default: `false`).
    pub include_attributes: bool,
    /// Require all emitted values to be concrete and resolve defaults (`-c`, default: `false`).
    pub concrete_only: bool,
    /// Resolve disjunctions with unique defaults to their default branch (default: `false`).
    pub resolve_defaults: bool,
    /// Emit `// <message>` comments alongside `_|_` bottom values (default: `true`).
    pub show_bottom_comments: bool,
    /// Spaces per indentation level when `use_tabs` is `false` (default: `4`).
    pub indent: usize,
    /// Indent with `\t` instead of spaces (default: `false`).
    pub use_tabs: bool,
    /// Append a trailing newline `\n` (default: `true`).
    pub trailing_newline: bool,
    /// Wrap the top-level struct in `{ ... }` braces instead of bare declarations (default: `false`).
    pub top_level_braces: bool,
}

/// The `All` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum All {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Braces` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Braces {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `ConcreteOnly` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcreteOnly {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Include` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Include {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Resolve` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolve {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Show` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `UseTabs` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UseTabs {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl CueOptions {
    /// Default `cue eval` options (definitions included; symbolic/incomplete allowed).
    #[inline]
    #[must_use]
    pub const fn eval() -> Self {
        Self {
            include_definitions: true,
            include_hidden: false,
            include_optional: false,
            include_attributes: false,
            concrete_only: false,
            resolve_defaults: false,
            show_bottom_comments: true,
            indent: 4,
            use_tabs: false,
            trailing_newline: true,
            top_level_braces: false,
        }
    }

    /// `cue eval -a` preset (includes definitions, hidden fields, and optional fields).
    #[inline]
    #[must_use]
    pub const fn all() -> Self {
        Self {
            include_definitions: true,
            include_hidden: true,
            include_optional: true,
            include_attributes: false,
            concrete_only: false,
            resolve_defaults: false,
            show_bottom_comments: true,
            indent: 4,
            use_tabs: false,
            trailing_newline: true,
            top_level_braces: false,
        }
    }

    /// `cue export --out cue` / concrete data preset (regular concrete fields only, defaults resolved).
    #[inline]
    #[must_use]
    pub const fn export() -> Self {
        Self {
            include_definitions: false,
            include_hidden: false,
            include_optional: false,
            include_attributes: false,
            concrete_only: true,
            resolve_defaults: true,
            show_bottom_comments: true,
            indent: 4,
            use_tabs: false,
            trailing_newline: true,
            top_level_braces: false,
        }
    }

    /// Enables or disables `--all` (`include_hidden` and `include_optional`).
    #[inline]
    #[must_use]
    pub const fn with_all(mut self, all: All) -> Self {
        let all = matches!(all, All::Yes);
        self.include_hidden = all;
        self.include_optional = all;
        self
    }

    /// Includes or excludes definitions (`#Def`).
    #[inline]
    #[must_use]
    pub const fn with_definitions(mut self, include: Include) -> Self {
        let include = matches!(include, Include::Yes);
        self.include_definitions = include;
        self
    }

    /// Includes or excludes hidden fields (`-H`).
    #[inline]
    #[must_use]
    pub const fn with_hidden(mut self, include: Include) -> Self {
        let include = matches!(include, Include::Yes);
        self.include_hidden = include;
        self
    }

    /// Includes or excludes optional fields (`-O`).
    #[inline]
    #[must_use]
    pub const fn with_optional(mut self, include: Include) -> Self {
        let include = matches!(include, Include::Yes);
        self.include_optional = include;
        self
    }

    /// Includes or excludes `@attr(...)` attributes (`-A`).
    #[inline]
    #[must_use]
    pub const fn with_attributes(mut self, include: Include) -> Self {
        let include = matches!(include, Include::Yes);
        self.include_attributes = include;
        self
    }

    /// Requires concrete values (`-c`), resolving unique disjunction defaults.
    #[inline]
    #[must_use]
    pub const fn with_concrete_only(mut self, concrete_only: ConcreteOnly) -> Self {
        let concrete_only = matches!(concrete_only, ConcreteOnly::Yes);
        self.concrete_only = concrete_only;
        if concrete_only {
            self.resolve_defaults = true;
        }
        self
    }

    /// Controls whether disjunctions with unique defaults collapse to their default branch.
    #[inline]
    #[must_use]
    pub const fn with_resolve_defaults(mut self, resolve: Resolve) -> Self {
        let resolve = matches!(resolve, Resolve::Yes);
        self.resolve_defaults = resolve;
        self
    }

    /// Controls whether `_|_` renders an explanatory `// message` comment.
    #[inline]
    #[must_use]
    pub const fn with_bottom_comments(mut self, show: Show) -> Self {
        let show = matches!(show, Show::Yes);
        self.show_bottom_comments = show;
        self
    }

    /// Sets indentation width in spaces.
    #[inline]
    #[must_use]
    pub const fn with_indent(mut self, indent: usize) -> Self {
        self.indent = indent;
        self
    }

    /// Uses `\t` indentation instead of spaces.
    #[inline]
    #[must_use]
    pub const fn with_use_tabs(mut self, use_tabs: UseTabs) -> Self {
        let use_tabs = matches!(use_tabs, UseTabs::Yes);
        self.use_tabs = use_tabs;
        self
    }

    /// Controls whether to append a trailing newline `\n`.
    #[inline]
    #[must_use]
    pub const fn with_trailing_newline(mut self, trailing_newline: TrailingNewline) -> Self {
        let trailing_newline = matches!(trailing_newline, TrailingNewline::Yes);
        self.trailing_newline = trailing_newline;
        self
    }

    /// Controls whether top-level structs are wrapped in `{ ... }`.
    #[inline]
    #[must_use]
    pub const fn with_top_level_braces(mut self, braces: Braces) -> Self {
        let braces = matches!(braces, Braces::Yes);
        self.top_level_braces = braces;
        self
    }
}

impl Default for CueOptions {
    #[inline]
    fn default() -> Self {
        Self::eval()
    }
}

impl ExportOptions for CueOptions {
    #[inline]
    fn format(&self) -> ExportFormat {
        ExportFormat::Cue
    }

    #[inline]
    fn trailing_newline(&self) -> bool {
        self.trailing_newline
    }
}

/// Configuration options for [`TextExporter`](crate::text::TextExporter).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextOptions {
    /// Append a trailing newline `\n` after the string (default: `true`, matching Go `cue export --out text`).
    pub trailing_newline: bool,
}

impl TextOptions {
    /// Default `cue export --out text` options (appends `\n`).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            trailing_newline: true,
        }
    }

    /// Raw string output without appending an extra trailing newline `\n`.
    #[inline]
    #[must_use]
    pub const fn verbatim() -> Self {
        Self {
            trailing_newline: false,
        }
    }

    /// Enables or disables the trailing newline `\n`.
    #[inline]
    #[must_use]
    pub const fn with_trailing_newline(mut self, trailing_newline: TrailingNewline) -> Self {
        let trailing_newline = matches!(trailing_newline, TrailingNewline::Yes);
        self.trailing_newline = trailing_newline;
        self
    }
}

impl Default for TextOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ExportOptions for TextOptions {
    #[inline]
    fn format(&self) -> ExportFormat {
        ExportFormat::Text
    }

    #[inline]
    fn trailing_newline(&self) -> bool {
        self.trailing_newline
    }
}
