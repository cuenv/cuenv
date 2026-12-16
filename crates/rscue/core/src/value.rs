//! Shared value-inspection and validator traits decoupling `rscue-stdlib`,
//! `rscue-export`, and `rscue-evaluator`.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use thiserror::Error;

use crate::intern::{LabelId, LabelKind};
use crate::num::{CueFloat, CueInt, CueNumber};
use crate::span::Span;

/// Discriminant for any node in the CUE value lattice.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ValueKind {
    /// The top variant.
    Top,
    /// The bottom variant.
    Bottom,
    /// The null variant.
    Null,
    /// The bool variant.
    Bool,
    /// The int variant.
    Int,
    /// The float variant.
    Float,
    /// The number variant.
    Number,
    /// The string variant.
    String,
    /// The bytes variant.
    Bytes,
    /// The struct variant.
    Struct,
    /// The list variant.
    List,
    /// The bound variant.
    Bound,
    /// The disjunction variant.
    Disjunction,
    /// The validator variant.
    Validator,
}

/// Reason classification for CUE bottom (`_|_`) values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BottomKind {
    /// The conflict variant.
    Conflict,
    /// The incomplete variant.
    Incomplete,
    /// The cycle variant.
    Cycle,
    /// The structural cycle variant.
    StructuralCycle,
    /// The not allowed field variant.
    NotAllowedField,
    /// The not concrete variant.
    NotConcrete,
    /// The user error variant.
    UserError,
    /// The eval error variant.
    EvalError,
}

impl BottomKind {
    /// Returns `true` if the error represents an unresolved/incomplete dependency
    /// rather than a hard conflict.
    #[inline]
    #[must_use]
    pub const fn is_incomplete(self) -> bool {
        matches!(self, Self::Incomplete | Self::NotConcrete)
    }

    /// Returns `true` if the error represents an evaluation cycle.
    #[inline]
    #[must_use]
    pub const fn is_cycle(self) -> bool {
        matches!(self, Self::Cycle | Self::StructuralCycle)
    }
}

/// Borrowed diagnostic view for a bottom (`_|_`) value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BottomInfo<'a> {
    /// The kind.
    pub kind: BottomKind,
    /// The message.
    pub message: Cow<'a, str>,
    /// The span.
    pub span: Span,
    /// The code.
    pub code: Option<Cow<'a, str>>,
}

/// Owned diagnostic payload stored inside [`MaterializedValue::Bottom`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BottomData {
    /// The kind.
    pub kind: BottomKind,
    /// The message.
    pub message: String,
    /// The span.
    pub span: Span,
    /// The code.
    pub code: Option<String>,
}

impl BottomData {
    /// Creates a [`BottomData`] error with a dummy span.
    pub fn new(kind: BottomKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            span: Span::dummy(),
            code: None,
        }
    }

    /// Attaches a source [`Span`].
    #[must_use]
    pub fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    /// Attaches a diagnostic code.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Borrows as a zero-copy [`BottomInfo`].
    #[inline]
    pub fn as_info(&self) -> BottomInfo<'_> {
        BottomInfo {
            kind: self.kind,
            message: Cow::Borrowed(&self.message),
            span: self.span,
            code: self.code.as_deref().map(Cow::Borrowed),
        }
    }
}

/// Unary bound operator in CUE (`!=`, `<`, `<=`, `>`, `>=`, `=~`, `!~`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BoundOp {
    /// The ne variant.
    Ne,
    /// The lt variant.
    Lt,
    /// The le variant.
    Le,
    /// The gt variant.
    Gt,
    /// The ge variant.
    Ge,
    /// The match variant.
    Match,
    /// The not match variant.
    NotMatch,
}

impl fmt::Display for BoundOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ne => f.write_str("!="),
            Self::Lt => f.write_str("<"),
            Self::Le => f.write_str("<="),
            Self::Gt => f.write_str(">"),
            Self::Ge => f.write_str(">="),
            Self::Match => f.write_str("=~"),
            Self::NotMatch => f.write_str("!~"),
        }
    }
}

/// Syntactic target to which a CUE `@attr(...)` is attached.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttrTarget {
    /// The field variant.
    Field,
    /// The struct variant.
    Struct,
    /// The package variant.
    Package,
}

/// CUE attribute (`@name(body)`), preserving raw source text for deduplication.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Attr {
    /// The name.
    pub name: String,
    /// The body.
    pub body: String,
    /// The raw.
    pub raw: String,
    /// The target.
    pub target: AttrTarget,
    /// The span.
    pub span: Span,
}

impl Attr {
    /// Creates a field-level attribute.
    pub fn new(name: impl Into<String>, body: impl Into<String>, raw: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            body: body.into(),
            raw: raw.into(),
            target: AttrTarget::Field,
            span: Span::dummy(),
        }
    }

    /// Overrides the attribute target (`Field`, `Struct`, or `Package`).
    #[must_use]
    pub fn with_target(mut self, target: AttrTarget) -> Self {
        self.target = target;
        self
    }

    /// Attaches a source [`Span`].
    #[must_use]
    pub fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    /// Returns the raw attribute string used for deduplication per the CUE spec.
    #[inline]
    #[must_use]
    pub fn dedup_key(&self) -> &str {
        &self.raw
    }
}

/// Metadata describing a field within a CUE struct.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct FieldInfo {
    /// The label.
    pub label: String,
    /// The label id.
    pub label_id: Option<LabelId>,
    /// The label kind.
    pub label_kind: LabelKind,
    /// The is optional.
    pub is_optional: bool,
    /// The is required.
    pub is_required: bool,
    /// The is definition.
    pub is_definition: bool,
    /// The is hidden.
    pub is_hidden: bool,
    /// The attrs.
    pub attrs: Vec<Attr>,
    /// Where the field's value comes from in the source: the span of its first
    /// conjunct, the equivalent of Go's `cue.Value.Pos()`. [`Span::dummy`] when the
    /// value has no source (synthetic fields and values built in memory).
    pub span: Span,
    /// The reference expression the field's value comes from, when exactly one
    /// does. [`Span::dummy`] otherwise.
    pub reference: Span,
}

/// The `Optional` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Optional {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// The `Required` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Required {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl FieldInfo {
    /// Creates metadata for a regular concrete field.
    pub fn regular(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            label_id: None,
            label_kind: LabelKind::Regular,
            is_optional: false,
            is_required: false,
            is_definition: false,
            is_hidden: false,
            attrs: Vec::new(),
            span: Span::dummy(),
            reference: Span::dummy(),
        }
    }

    /// Creates metadata for a definition (`#foo`).
    pub fn definition(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            label_id: None,
            label_kind: LabelKind::Definition,
            is_optional: false,
            is_required: false,
            is_definition: true,
            is_hidden: false,
            attrs: Vec::new(),
            span: Span::dummy(),
            reference: Span::dummy(),
        }
    }

    /// Marks the field as optional (`foo?: ...`).
    #[must_use]
    pub fn optional(mut self, optional: Optional) -> Self {
        let optional = matches!(optional, Optional::Yes);
        self.is_optional = optional;
        self
    }

    /// Marks the field as required (`foo!: ...`).
    #[must_use]
    pub fn required(mut self, required: Required) -> Self {
        let required = matches!(required, Required::Yes);
        self.is_required = required;
        self
    }

    /// Attaches field attributes.
    #[must_use]
    pub fn with_attrs(mut self, attrs: Vec<Attr>) -> Self {
        self.attrs = attrs;
        self
    }

    /// Returns `true` if this field should be emitted during data export (JSON/YAML/etc.).
    #[inline]
    #[must_use]
    pub fn is_exported_data(&self) -> bool {
        self.label_kind.is_regular() && !self.is_optional && !self.is_definition && !self.is_hidden
    }
}

/// Error returned when a [`ValidatorConstraint`] or [`ValidatorFn`] rejects a value or arguments.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct ValidatorError {
    /// The kind.
    pub kind: BottomKind,
    /// The message.
    pub message: String,
}

impl ValidatorError {
    /// Creates a new [`ValidatorError`].
    pub fn new(kind: BottomKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Shorthand for a user/validation conflict error.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(BottomKind::Conflict, message)
    }

    /// Shorthand for an incomplete / non-concrete argument error.
    pub fn incomplete(message: impl Into<String>) -> Self {
        Self::new(BottomKind::Incomplete, message)
    }
}

/// Constraint-mode stdlib validator (e.g. `strings.MinRunes(3)`, `time.Format(time.RFC3339)`).
///
/// Unified with CUE values by calling [`ValidatorConstraint::validate`].
pub trait ValidatorConstraint: Send + Sync + fmt::Debug {
    /// Optional evaluator-owned constraint that needs access to the live graph.
    /// Standalone validators can use the default implementation.
    fn evaluator_constraint(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Fully qualified builtin name (e.g. `"strings.MinRunes"`).
    fn name(&self) -> &str;

    /// Base CUE type kind constrained by this validator (default [`ValueKind::Top`]).
    fn expected_kind(&self) -> ValueKind {
        ValueKind::Top
    }

    /// Validates `value` against the constraint, returning `Ok(())` when satisfied.
    ///
    /// # Errors
    ///
    /// Returns an error if validate fails.
    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError>;

    /// Human-readable representation of the validator and its bound arguments.
    fn describe(&self) -> String {
        self.name().to_string()
    }
}

/// Callable stdlib builtin / validator factory invoked by the evaluator.
pub trait ValidatorFn: Send + Sync + fmt::Debug {
    /// Fully qualified builtin name (e.g. `"strings.MinRunes"` or `"list.UniqueItems"`).
    fn name(&self) -> &str;

    /// Evaluates the builtin call on `args`, returning either a concrete value or
    /// a [`MaterializedValue::Validator`] when invoked in constraint form.
    ///
    /// # Errors
    ///
    /// Returns an error if call fails.
    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError>;

    /// Constructs a [`ValidatorConstraint`] directly from constraint-form arguments.
    ///
    /// # Errors
    ///
    /// Returns an error if as validator fails.
    fn as_validator(
        &self,
        args: &[&dyn ValueView],
    ) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
        let _ = args;
        Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("{} cannot be used as a validator constraint", self.name()),
        ))
    }
}

/// Read-only inspection trait over any evaluated CUE value.
///
/// Decouples `rscue-stdlib` and `rscue-export` from `rscue-evaluator`'s internal
/// graph representation. Designed to support zero-copy static dispatch
/// (`<V: ValueView>`) on hot paths as well as `&dyn ValueView` across cold
/// validator/builtin boundaries.
pub trait ValueView {
    /// Returns the lattice node kind.
    fn kind(&self) -> ValueKind;

    /// Returns `true` if the value is concrete (recursively for structs/lists).
    fn is_concrete(&self) -> bool;

    /// Returns `true` if the value is bottom (`_|_`).
    #[inline]
    fn is_bottom(&self) -> bool {
        self.kind() == ValueKind::Bottom
    }

    /// Returns `true` if the value is top (`_`).
    #[inline]
    fn is_top(&self) -> bool {
        self.kind() == ValueKind::Top
    }

    /// Returns the concrete boolean value if `kind() == ValueKind::Bool` and concrete.
    #[inline]
    fn as_bool(&self) -> Option<bool> {
        None
    }

    /// Returns the concrete integer value if `kind() == ValueKind::Int` and concrete.
    #[inline]
    fn as_int(&self) -> Option<&CueInt> {
        None
    }

    /// Returns the concrete float value if `kind() == ValueKind::Float` and concrete.
    #[inline]
    fn as_float(&self) -> Option<&CueFloat> {
        None
    }

    /// Returns a concrete [`CueNumber`] if this value is a concrete `Int` or `Float`.
    #[inline]
    fn as_number(&self) -> Option<CueNumber> {
        if let Some(i) = self.as_int() {
            Some(CueNumber::Int(i.clone()))
        } else {
            self.as_float().map(|f| CueNumber::Float(f.clone()))
        }
    }

    /// Returns the concrete string slice if `kind() == ValueKind::String` and concrete.
    #[inline]
    fn as_str(&self) -> Option<&str> {
        None
    }

    /// Returns the concrete byte slice if `kind() == ValueKind::Bytes` and concrete.
    #[inline]
    fn as_bytes(&self) -> Option<&[u8]> {
        None
    }

    /// Returns diagnostic information if this value is bottom (`_|_`).
    #[inline]
    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        None
    }

    /// Returns the number of fields in a struct (0 for non-structs).
    #[inline]
    fn struct_len(&self) -> usize {
        0
    }

    /// Returns the `index`-th struct field's metadata and child value view.
    #[inline]
    fn struct_field(&self, _index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        None
    }

    /// Looks up a regular struct field by label name.
    #[inline]
    fn lookup_field(&self, name: &str) -> Option<&dyn ValueView> {
        for i in 0..self.struct_len() {
            if let Some((info, val)) = self.struct_field(i)
                && info.label == name
            {
                return Some(val);
            }
        }
        None
    }

    /// Returns struct-level attributes attached to this value.
    #[inline]
    fn struct_attrs(&self) -> &[Attr] {
        &[]
    }

    /// Whether an unresolved guard or computed label leaves the field set unknown.
    /// Known fields may still be selected from such a struct.
    #[inline]
    fn struct_has_pending_fields(&self) -> bool {
        false
    }

    /// Returns `true` if the struct is closed (cannot accept unmentioned fields).
    #[inline]
    fn struct_is_closed(&self) -> bool {
        false
    }

    /// Returns the number of pattern constraints (`[pattern]: constraint`) on a struct.
    #[inline]
    fn pattern_constraint_len(&self) -> usize {
        0
    }

    /// Returns the `index`-th `(pattern_key, value_constraint)` pair on a struct.
    #[inline]
    fn pattern_constraint(&self, _index: usize) -> Option<(&dyn ValueView, &dyn ValueView)> {
        None
    }

    /// Returns the number of concrete elements in a list (0 for non-lists).
    #[inline]
    fn list_len(&self) -> usize {
        0
    }

    /// Returns the `index`-th list element.
    #[inline]
    fn list_elem(&self, _index: usize) -> Option<&dyn ValueView> {
        None
    }

    /// Returns where the `index`-th list element comes from in the source, like
    /// [`FieldInfo::span`] does for a field. [`Span::dummy`] when it has no source.
    #[inline]
    fn list_elem_span(&self, _index: usize) -> Span {
        Span::dummy()
    }

    /// Returns the reference expression the `index`-th list element comes from,
    /// like [`FieldInfo::reference`]. [`Span::dummy`] when there is none.
    #[inline]
    fn list_elem_reference(&self, _index: usize) -> Span {
        Span::dummy()
    }

    /// Returns `true` if a list is open (`[a, b, ...]`).
    #[inline]
    fn list_is_open(&self) -> bool {
        false
    }

    /// Returns the open-list tail element constraint (`[a, ...T]`), if present.
    #[inline]
    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        None
    }

    /// Returns the number of bound constraints (1 for a single bound, >1 for conjoined bounds).
    #[inline]
    fn bound_len(&self) -> usize {
        0
    }

    /// Returns the `index`-th `(BoundOp, bound_value)` pair.
    #[inline]
    fn bound_at(&self, _index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        None
    }

    /// Returns the primary bound `(BoundOp, bound_value)` if `bound_len() > 0`.
    #[inline]
    fn bound_info(&self) -> Option<(BoundOp, &dyn ValueView)> {
        self.bound_at(0)
    }

    /// Returns the number of disjunction branches (0 for non-disjunctions).
    #[inline]
    fn disjunction_len(&self) -> usize {
        0
    }

    /// Returns the `index`-th disjunction branch `(is_default, branch_view)`.
    #[inline]
    fn disjunction_variant(&self, _index: usize) -> Option<(bool, &dyn ValueView)> {
        None
    }

    /// Returns the default branch view for a disjunction, if a unique default exists.
    #[inline]
    fn default_view(&self) -> Option<&dyn ValueView> {
        None
    }

    /// Returns the [`ValidatorConstraint`] if `kind() == ValueKind::Validator`.
    #[inline]
    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        None
    }
}

/// Ergonomic iterator helpers layered over any [`ValueView`].
pub trait ValueViewExt: ValueView {
    /// Iterates over all struct `(FieldInfo, &dyn ValueView)` entries.
    fn iter_fields(&self) -> impl Iterator<Item = (FieldInfo, &dyn ValueView)> {
        (0..self.struct_len()).filter_map(|i| self.struct_field(i))
    }

    /// Iterates over all list element views.
    fn iter_list(&self) -> impl Iterator<Item = &dyn ValueView> {
        (0..self.list_len()).filter_map(|i| self.list_elem(i))
    }

    /// Iterates over all pattern constraint `(pattern, value)` pairs on a struct.
    fn iter_pattern_constraints(&self) -> impl Iterator<Item = (&dyn ValueView, &dyn ValueView)> {
        (0..self.pattern_constraint_len()).filter_map(|i| self.pattern_constraint(i))
    }

    /// Iterates over all `(BoundOp, &dyn ValueView)` bounds.
    fn iter_bounds(&self) -> impl Iterator<Item = (BoundOp, &dyn ValueView)> {
        (0..self.bound_len()).filter_map(|i| self.bound_at(i))
    }

    /// Iterates over all `(is_default, &dyn ValueView)` disjunction branches.
    fn iter_disjunction(&self) -> impl Iterator<Item = (bool, &dyn ValueView)> {
        (0..self.disjunction_len()).filter_map(|i| self.disjunction_variant(i))
    }
}

impl<T: ValueView + ?Sized> ValueViewExt for T {}

/// Struct storage used by [`MaterializedValue::Struct`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaterializedStruct {
    /// The fields.
    pub fields: IndexMap<String, (FieldInfo, MaterializedValue)>,
    /// The patterns.
    pub patterns: Vec<(MaterializedValue, MaterializedValue)>,
    /// The attrs.
    pub attrs: Vec<Attr>,
    /// The is closed.
    pub is_closed: bool,
}

/// The `Closed` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl MaterializedStruct {
    /// Creates an empty open struct.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the struct as closed.
    #[must_use]
    pub fn closed(mut self, closed: Closed) -> Self {
        let closed = matches!(closed, Closed::Yes);
        self.is_closed = closed;
        self
    }

    /// Inserts a regular field.
    #[must_use]
    pub fn with_field(mut self, name: impl Into<String>, value: MaterializedValue) -> Self {
        let label = name.into();
        let info = FieldInfo::regular(label.clone());
        self.fields.insert(label, (info, value));
        self
    }

    /// Inserts a field with explicit [`FieldInfo`].
    #[must_use]
    pub fn with_field_info(mut self, info: FieldInfo, value: MaterializedValue) -> Self {
        self.fields.insert(info.label.clone(), (info, value));
        self
    }

    /// Adds a pattern constraint `[pattern]: constraint`.
    #[must_use]
    pub fn with_pattern(
        mut self,
        pattern: MaterializedValue,
        constraint: MaterializedValue,
    ) -> Self {
        self.patterns.push((pattern, constraint));
        self
    }

    /// Adds a struct-level attribute.
    #[must_use]
    pub fn with_attr(mut self, attr: Attr) -> Self {
        self.attrs.push(attr);
        self
    }
}

/// List storage used by [`MaterializedValue::List`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaterializedList {
    /// The elements.
    pub elements: Vec<MaterializedValue>,
    /// The is open.
    pub is_open: bool,
    /// The open elem.
    pub open_elem: Option<Box<MaterializedValue>>,
}

impl MaterializedList {
    /// Creates a closed list from concrete/symbolic elements.
    #[must_use]
    pub fn closed(elements: Vec<MaterializedValue>) -> Self {
        Self {
            elements,
            is_open: false,
            open_elem: None,
        }
    }

    /// Creates an open list (`[elems..., ...open_elem]`).
    pub fn open(elements: Vec<MaterializedValue>, open_elem: Option<MaterializedValue>) -> Self {
        Self {
            elements,
            is_open: true,
            open_elem: open_elem.map(Box::new),
        }
    }
}

/// Single branch inside [`MaterializedValue::Disjunction`].
#[derive(Clone, Debug, PartialEq)]
pub struct DisjunctionVariant {
    /// The is default.
    pub is_default: bool,
    /// The value.
    pub value: MaterializedValue,
}

/// Lightweight concrete/symbolic CUE value used for stdlib returns and testing.
#[derive(Clone, Debug)]
pub enum MaterializedValue {
    /// The top variant.
    Top,
    /// The bottom variant.
    Bottom(BottomData),
    /// The null variant.
    Null,
    /// The bool variant.
    Bool(Option<bool>),
    /// The int variant.
    Int(Option<CueInt>),
    /// The float variant.
    Float(Option<CueFloat>),
    /// The number variant.
    Number,
    /// The string variant.
    String(Option<String>),
    /// The bytes variant.
    Bytes(Option<Vec<u8>>),
    /// The struct variant.
    Struct(MaterializedStruct),
    /// The list variant.
    List(MaterializedList),
    /// The bound variant.
    Bound(Vec<(BoundOp, Self)>),
    /// The disjunction variant.
    Disjunction {
        /// The variants.
        variants: Vec<DisjunctionVariant>,
        /// The default index.
        default_index: Option<usize>,
    },
    /// The validator variant.
    Validator(Arc<dyn ValidatorConstraint>),
}

impl MaterializedValue {
    /// Concrete integer constructor from `i64`.
    #[inline]
    #[must_use]
    pub const fn int(v: i64) -> Self {
        Self::Int(Some(CueInt::Small(v as i128)))
    }

    /// Concrete string constructor.
    #[inline]
    pub fn string(v: impl Into<String>) -> Self {
        Self::String(Some(v.into()))
    }

    /// Concrete bytes constructor.
    #[inline]
    pub fn bytes(v: impl Into<Vec<u8>>) -> Self {
        Self::Bytes(Some(v.into()))
    }

    /// Bottom constructor.
    #[inline]
    pub fn bottom(kind: BottomKind, message: impl Into<String>) -> Self {
        Self::Bottom(BottomData::new(kind, message))
    }

    /// Single bound constructor.
    #[inline]
    #[must_use]
    pub fn bound(op: BoundOp, rhs: Self) -> Self {
        Self::Bound(vec![(op, rhs)])
    }

    /// Disjunction constructor, automatically resolving a unique default if present.
    #[must_use]
    pub fn disjunction(variants: Vec<DisjunctionVariant>) -> Self {
        let mut default_idx = None;
        let mut default_count = 0usize;
        for (i, v) in variants.iter().enumerate() {
            if v.is_default {
                default_idx = Some(i);
                default_count += 1;
            }
        }
        Self::Disjunction {
            variants,
            default_index: (default_count == 1).then_some(default_idx).flatten(),
        }
    }
}

impl PartialEq for MaterializedValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Top, Self::Top) | (Self::Null, Self::Null) | (Self::Number, Self::Number) => {
                true
            }
            (Self::Bottom(a), Self::Bottom(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::Struct(a), Self::Struct(b)) => a == b,
            (Self::List(a), Self::List(b)) => a == b,
            (Self::Bound(a), Self::Bound(b)) => a == b,
            (
                Self::Disjunction {
                    variants: va,
                    default_index: da,
                },
                Self::Disjunction {
                    variants: vb,
                    default_index: db,
                },
            ) => va == vb && da == db,
            (Self::Validator(a), Self::Validator(b)) => {
                Arc::ptr_eq(a, b) || (a.name() == b.name() && a.describe() == b.describe())
            }
            _ => false,
        }
    }
}

impl ValueView for MaterializedValue {
    fn kind(&self) -> ValueKind {
        match self {
            Self::Top => ValueKind::Top,
            Self::Bottom(_) => ValueKind::Bottom,
            Self::Null => ValueKind::Null,
            Self::Bool(_) => ValueKind::Bool,
            Self::Int(_) => ValueKind::Int,
            Self::Float(_) => ValueKind::Float,
            Self::Number => ValueKind::Number,
            Self::String(_) => ValueKind::String,
            Self::Bytes(_) => ValueKind::Bytes,
            Self::Struct(_) => ValueKind::Struct,
            Self::List(_) => ValueKind::List,
            Self::Bound(_) => ValueKind::Bound,
            Self::Disjunction { .. } => ValueKind::Disjunction,
            Self::Validator(_) => ValueKind::Validator,
        }
    }

    #[expect(
        clippy::match_same_arms,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn is_concrete(&self) -> bool {
        match self {
            Self::Null => true,
            Self::Bool(Some(_))
            | Self::Int(Some(_))
            | Self::Float(Some(_))
            | Self::String(Some(_))
            | Self::Bytes(Some(_)) => true,
            Self::Struct(s) => s
                .fields
                .values()
                .filter(|(info, _)| info.is_exported_data())
                .all(|(_, val)| val.is_concrete()),
            Self::List(l) => !l.is_open && l.elements.iter().all(ValueView::is_concrete),
            Self::Top
            | Self::Bottom(_)
            | Self::Bool(None)
            | Self::Int(None)
            | Self::Float(None)
            | Self::Number
            | Self::String(None)
            | Self::Bytes(None)
            | Self::Bound(_)
            | Self::Disjunction { .. }
            | Self::Validator(_) => false,
        }
    }

    #[inline]
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => *b,
            _ => None,
        }
    }

    #[inline]
    fn as_int(&self) -> Option<&CueInt> {
        match self {
            Self::Int(Some(i)) => Some(i),
            _ => None,
        }
    }

    #[inline]
    fn as_float(&self) -> Option<&CueFloat> {
        match self {
            Self::Float(Some(f)) => Some(f),
            _ => None,
        }
    }

    #[inline]
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(Some(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    #[inline]
    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(Some(b)) => Some(b.as_slice()),
            _ => None,
        }
    }

    #[inline]
    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        match self {
            Self::Bottom(b) => Some(b.as_info()),
            _ => None,
        }
    }

    #[inline]
    fn struct_len(&self) -> usize {
        match self {
            Self::Struct(s) => s.fields.len(),
            _ => 0,
        }
    }

    #[inline]
    fn struct_field(&self, index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        match self {
            Self::Struct(s) => s
                .fields
                .get_index(index)
                .map(|(_, (info, val))| (info.clone(), val as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn lookup_field(&self, name: &str) -> Option<&dyn ValueView> {
        match self {
            Self::Struct(s) => s.fields.get(name).map(|(_, val)| val as &dyn ValueView),
            _ => None,
        }
    }

    #[inline]
    fn struct_attrs(&self) -> &[Attr] {
        match self {
            Self::Struct(s) => &s.attrs,
            _ => &[],
        }
    }

    #[inline]
    fn struct_is_closed(&self) -> bool {
        match self {
            Self::Struct(s) => s.is_closed,
            _ => false,
        }
    }

    #[inline]
    fn pattern_constraint_len(&self) -> usize {
        match self {
            Self::Struct(s) => s.patterns.len(),
            _ => 0,
        }
    }

    #[inline]
    fn pattern_constraint(&self, index: usize) -> Option<(&dyn ValueView, &dyn ValueView)> {
        match self {
            Self::Struct(s) => s
                .patterns
                .get(index)
                .map(|(p, v)| (p as &dyn ValueView, v as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn list_len(&self) -> usize {
        match self {
            Self::List(l) => l.elements.len(),
            _ => 0,
        }
    }

    #[inline]
    fn list_elem(&self, index: usize) -> Option<&dyn ValueView> {
        match self {
            Self::List(l) => l.elements.get(index).map(|v| v as &dyn ValueView),
            _ => None,
        }
    }

    #[inline]
    fn list_is_open(&self) -> bool {
        match self {
            Self::List(l) => l.is_open,
            _ => false,
        }
    }

    #[inline]
    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        match self {
            Self::List(l) => l.open_elem.as_deref().map(|v| v as &dyn ValueView),
            _ => None,
        }
    }

    #[inline]
    fn bound_len(&self) -> usize {
        match self {
            Self::Bound(bounds) => bounds.len(),
            _ => 0,
        }
    }

    #[inline]
    fn bound_at(&self, index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        match self {
            Self::Bound(bounds) => bounds
                .get(index)
                .map(|(op, val)| (*op, val as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn disjunction_len(&self) -> usize {
        match self {
            Self::Disjunction { variants, .. } => variants.len(),
            _ => 0,
        }
    }

    #[inline]
    fn disjunction_variant(&self, index: usize) -> Option<(bool, &dyn ValueView)> {
        match self {
            Self::Disjunction { variants, .. } => variants
                .get(index)
                .map(|v| (v.is_default, &v.value as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn default_view(&self) -> Option<&dyn ValueView> {
        match self {
            Self::Disjunction {
                variants,
                default_index: Some(idx),
            } => variants.get(*idx).map(|v| &v.value as &dyn ValueView),
            _ => None,
        }
    }

    #[inline]
    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        match self {
            Self::Validator(v) => Some(v.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct MinRunesValidator(usize);

    impl ValidatorConstraint for MinRunesValidator {
        fn name(&self) -> &str {
            "strings.MinRunes"
        }

        fn expected_kind(&self) -> ValueKind {
            ValueKind::String
        }

        fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
            let Some(s) = value.as_str() else {
                return Err(ValidatorError::incomplete("expected concrete string"));
            };
            let count = s.chars().count();
            if count >= self.0 {
                Ok(())
            } else {
                Err(ValidatorError::conflict(format!(
                    "string has {count} runes, minimum is {}",
                    self.0
                )))
            }
        }

        fn describe(&self) -> String {
            format!("strings.MinRunes({})", self.0)
        }
    }

    #[derive(Debug)]
    struct MinRunesFn;

    impl ValidatorFn for MinRunesFn {
        fn name(&self) -> &str {
            "strings.MinRunes"
        }

        fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
            match args {
                [n] => {
                    let Some(min) = n.as_int().and_then(CueInt::to_i64) else {
                        return Err(ValidatorError::incomplete("expected concrete integer"));
                    };
                    if min < 0 {
                        return Err(ValidatorError::conflict("negative rune count"));
                    }
                    Ok(MaterializedValue::Validator(Arc::new(MinRunesValidator(
                        usize::try_from(min).unwrap_or(0),
                    ))))
                }
                [s, n] => {
                    let v = self.as_validator(&[*n])?;
                    v.validate(*s)?;
                    Ok(MaterializedValue::Bool(Some(true)))
                }
                _ => Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "expected 1 or 2 arguments",
                )),
            }
        }

        fn as_validator(
            &self,
            args: &[&dyn ValueView],
        ) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
            match args {
                [n] => {
                    let Some(min) = n.as_int().and_then(CueInt::to_i64) else {
                        return Err(ValidatorError::incomplete("expected concrete integer"));
                    };
                    Ok(Arc::new(MinRunesValidator(
                        usize::try_from(min.max(0)).unwrap_or(0),
                    )))
                }
                _ => Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "expected 1 argument",
                )),
            }
        }
    }

    fn inspect_static<V: ValueView>(v: &V) -> (ValueKind, bool) {
        (v.kind(), v.is_concrete())
    }

    #[test]
    fn value_view_struct_list_bound_disjunction_and_bottom() {
        let s = MaterializedValue::Struct(
            MaterializedStruct::new()
                .closed(Closed::Yes)
                .with_attr(Attr::new("pkg", "demo", "@pkg(demo)").with_target(AttrTarget::Struct))
                .with_field("name", MaterializedValue::string("rscue"))
                .with_field_info(
                    FieldInfo::regular("opt").optional(Optional::Yes),
                    MaterializedValue::Int(None),
                )
                .with_field_info(
                    FieldInfo::definition("#Schema"),
                    MaterializedValue::String(None),
                )
                .with_pattern(
                    MaterializedValue::String(None),
                    MaterializedValue::bound(BoundOp::Ge, MaterializedValue::int(0)),
                ),
        );

        assert_eq!(inspect_static(&s), (ValueKind::Struct, true));
        assert!(s.struct_is_closed());
        assert_eq!(s.struct_len(), 3);
        assert_eq!(s.struct_attrs().len(), 1);
        assert_eq!(s.struct_attrs()[0].dedup_key(), "@pkg(demo)");
        assert_eq!(
            s.lookup_field("name").and_then(ValueView::as_str),
            Some("rscue")
        );
        assert_eq!(s.pattern_constraint_len(), 1);
        let (pat, val) = s.pattern_constraint(0).unwrap();
        assert_eq!(pat.kind(), ValueKind::String);
        assert_eq!(val.bound_info().unwrap().0, BoundOp::Ge);
        assert_eq!(
            val.bound_info().unwrap().1.as_int(),
            Some(&CueInt::Small(0))
        );

        let open_list = MaterializedValue::List(MaterializedList::open(
            vec![MaterializedValue::int(1), MaterializedValue::int(2)],
            Some(MaterializedValue::Int(None)),
        ));
        assert_eq!(open_list.kind(), ValueKind::List);
        assert!(!open_list.is_concrete());
        assert!(open_list.list_is_open());
        assert_eq!(open_list.list_len(), 2);
        assert_eq!(open_list.list_open_elem().unwrap().kind(), ValueKind::Int);

        let disj = MaterializedValue::disjunction(vec![
            DisjunctionVariant {
                is_default: true,
                value: MaterializedValue::string("prod"),
            },
            DisjunctionVariant {
                is_default: false,
                value: MaterializedValue::string("staging"),
            },
        ]);
        assert_eq!(disj.kind(), ValueKind::Disjunction);
        assert_eq!(disj.disjunction_len(), 2);
        assert_eq!(
            disj.default_view().and_then(ValueView::as_str),
            Some("prod")
        );

        let err = MaterializedValue::bottom(BottomKind::Conflict, "mismatched types");
        let info = err.bottom_info().unwrap();
        assert_eq!(info.kind, BottomKind::Conflict);
        assert_eq!(info.message, "mismatched types");
    }

    #[test]
    fn validator_constraint_and_fn_standalone_and_unified() {
        let min_fn = MinRunesFn;
        let arg = MaterializedValue::int(3);
        let constraint_val = min_fn.call(&[&arg]).unwrap();
        assert_eq!(constraint_val.kind(), ValueKind::Validator);
        let validator = constraint_val.validator().unwrap();
        assert_eq!(validator.expected_kind(), ValueKind::String);
        assert_eq!(validator.describe(), "strings.MinRunes(3)");

        let ok_str = MaterializedValue::string("cue");
        let short_str = MaterializedValue::string("hi");
        assert!(validator.validate(&ok_str).is_ok());
        assert!(validator.validate(&short_str).is_err());

        // Standalone 2-arg call
        let res = min_fn.call(&[&ok_str, &arg]).unwrap();
        assert_eq!(res.as_bool(), Some(true));
        assert!(min_fn.call(&[&short_str, &arg]).is_err());

        // ValueViewExt iterators & non-concrete definition/optional fields do not break struct concreteness
        let s = MaterializedValue::Struct(
            MaterializedStruct::new()
                .with_field("a", MaterializedValue::int(1))
                .with_field_info(
                    FieldInfo::definition("#Def"),
                    MaterializedValue::String(None),
                ),
        );
        assert!(s.is_concrete());
        let labels: Vec<String> = s.iter_fields().map(|(info, _)| info.label).collect();
        assert_eq!(labels, vec!["a", "#Def"]);
    }
}
