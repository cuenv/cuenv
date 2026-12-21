//! Schema traversal for scalar reference destinations.

use std::collections::BTreeMap;

use super::{ConfigurationSelector, DestinationPath};
use crate::error::Result;
use crate::schema::{Attribute, Block, NestedAttributes, NestedBlock, Nesting, Presence};
use crate::type_system::{PathStep, Type, Value};

/// Type and inherited sensitivity of a validated scalar destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceDestination {
    value_type: Type,
    sensitive: bool,
    write_only: bool,
    set: Option<DestinationPath>,
}

impl ReferenceDestination {
    pub(crate) fn classify(
        block: &Block,
        selectors: &[ConfigurationSelector],
    ) -> Result<DestinationPath> {
        let mut cursor = Cursor {
            shape: Shape::Block(block),
            sensitive: false,
            write_only: false,
        };
        let mut steps = Vec::with_capacity(selectors.len());
        for selector in selectors {
            let step = cursor.selector_step(selector);
            let path = DestinationPath::try_from({
                let mut prefix = steps.clone();
                prefix.push(cursor.diagnostic_step(&step));
                prefix
            })?;
            cursor = cursor
                .select(&step)
                .map_err(|reason| path.problem(reason))?;
            steps.push(step);
        }
        let path = DestinationPath::try_from(steps)?;
        Self::for_path(block, &path)?;
        Ok(path)
    }

    /// The exact scalar type required at the selected position.
    #[must_use]
    pub const fn value_type(&self) -> &Type {
        &self.value_type
    }

    /// Whether the leaf or an ancestor attribute is marked sensitive.
    #[must_use]
    pub const fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    /// Whether the destination is a string argument the provider marks write-only.
    /// Its value reaches the provider at apply and is never planned or stored.
    #[must_use]
    pub const fn is_write_only(&self) -> bool {
        self.write_only
    }

    /// The outermost set the destination is in, if any. Members of a set have no
    /// position of their own: equal ones merge once their values are known, so
    /// a position below this path is only valid until then.
    #[must_use]
    pub const fn set(&self) -> Option<&DestinationPath> {
        self.set.as_ref()
    }

    /// Whether a resolved value has this exact scalar type. Unknown, null and
    /// composite values are refused; planning handles unknown outputs separately.
    /// Concrete dynamic wrappers must agree with the destination type too.
    #[must_use]
    pub fn accepts(&self, value: &Value) -> bool {
        match value {
            Value::Typed(typed) => {
                typed.value_type == self.value_type && self.accepts(&typed.value)
            }
            Value::Boolean(_) => self.value_type == Type::Boolean,
            Value::Number(_) => self.value_type == Type::Number,
            Value::String(_) => self.value_type == Type::String,
            Value::Null | Value::Unknown | Value::List(_) | Value::Object(_) => false,
        }
    }

    pub(crate) fn for_path(block: &Block, path: &DestinationPath) -> Result<Self> {
        let mut cursor = Cursor {
            shape: Shape::Block(block),
            sensitive: false,
            write_only: false,
        };
        let mut diagnostic_steps = Vec::new();
        let mut set = None;
        for (depth, step) in path.steps().iter().enumerate() {
            if set.is_none() && cursor.is_set() {
                set = Some(DestinationPath::try_from(path.steps()[..depth].to_vec())?);
            }
            diagnostic_steps.push(cursor.diagnostic_step(step));
            let diagnostic = DestinationPath::try_from(diagnostic_steps.clone())?;
            cursor = cursor
                .select(step)
                .map_err(|reason| diagnostic.problem(reason))?;
        }
        let value_type = match cursor.shape {
            Shape::Type(value_type @ (Type::Boolean | Type::Number | Type::String)) => {
                value_type.clone()
            }
            Shape::Type(Type::Dynamic) => {
                return Err(path.problem("references cannot target unresolved dynamic types"));
            }
            _ => return Err(path.problem("references require a scalar destination")),
        };
        if cursor.write_only && value_type != Type::String {
            return Err(path.problem("a write-only argument takes a string reference"));
        }
        if cursor.write_only && set.is_some() {
            return Err(path.problem("a write-only argument inside a set cannot take a reference"));
        }
        Ok(Self {
            value_type,
            sensitive: cursor.sensitive,
            write_only: cursor.write_only,
            set,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Shape<'schema> {
    Block(&'schema Block),
    Attributes(&'schema BTreeMap<String, Attribute>),
    NestedAttributes(&'schema NestedAttributes),
    NestedBlock(&'schema NestedBlock),
    Type(&'schema Type),
}

#[derive(Debug, Clone, Copy)]
struct Cursor<'schema> {
    shape: Shape<'schema>,
    sensitive: bool,
    /// The attribute just selected is write-only: it can be a destination but
    /// nothing below it can.
    write_only: bool,
}

type TraversalResult<'schema> = std::result::Result<Cursor<'schema>, &'static str>;

impl<'schema> Cursor<'schema> {
    const fn is_set(self) -> bool {
        match self.shape {
            Shape::Type(value_type) => matches!(value_type, Type::Set(_)),
            Shape::NestedAttributes(nested) => matches!(nested.nesting, Nesting::Set),
            Shape::NestedBlock(nested) => matches!(nested.nesting, Nesting::Set),
            Shape::Block(_) | Shape::Attributes(_) => false,
        }
    }

    fn selector_step(self, selector: &ConfigurationSelector) -> PathStep {
        let name = match selector {
            ConfigurationSelector::Field(name) => name,
            ConfigurationSelector::Index(index) => return PathStep::Index(*index),
        };
        match self.shape {
            Shape::Type(Type::Map(_)) => PathStep::Key(name.clone()),
            Shape::NestedAttributes(nested) => match nested.nesting {
                Nesting::Map => PathStep::Key(name.clone()),
                _ => PathStep::Attribute(name.clone()),
            },
            Shape::NestedBlock(nested) => match nested.nesting {
                Nesting::Map => PathStep::Key(name.clone()),
                _ => PathStep::Attribute(name.clone()),
            },
            _ => PathStep::Attribute(name.clone()),
        }
    }

    // A field selector is only safe to display after the schema recognizes it.
    // Scalar, dynamic and collection shapes cannot classify arbitrary labels.
    fn diagnostic_step(self, step: &PathStep) -> PathStep {
        match step {
            PathStep::Attribute(name) if !self.has_schema_attribute(name) => {
                PathStep::Attribute("<hidden field>".into())
            }
            _ => step.clone(),
        }
    }

    fn has_schema_attribute(self, name: &str) -> bool {
        match self.shape {
            Shape::Block(block) => {
                block.attributes.contains_key(name) || block.blocks.contains_key(name)
            }
            Shape::Attributes(attributes) => attributes.contains_key(name),
            Shape::Type(Type::Object(attributes)) => attributes.contains_key(name),
            Shape::NestedAttributes(nested)
                if matches!(nested.nesting, Nesting::Single | Nesting::Group) =>
            {
                nested.attributes.contains_key(name)
            }
            Shape::NestedBlock(nested)
                if matches!(nested.nesting, Nesting::Single | Nesting::Group) =>
            {
                nested.block.attributes.contains_key(name) || nested.block.blocks.contains_key(name)
            }
            _ => false,
        }
    }

    fn select(self, step: &PathStep) -> TraversalResult<'schema> {
        if self.write_only {
            return Err("a reference cannot traverse a write-only attribute");
        }
        let selected = match self.shape {
            Shape::Block(block) => {
                let PathStep::Attribute(name) = step else {
                    return Err("a block requires an attribute step");
                };
                match (block.attributes.get(name), block.blocks.get(name)) {
                    (Some(_), Some(_)) => {
                        return Err("provider schema has an ambiguous field name");
                    }
                    (Some(attribute), None) => Self::from_attribute(attribute)?,
                    (None, Some(nested)) => Self {
                        shape: Shape::NestedBlock(nested),
                        sensitive: false,
                        write_only: false,
                    },
                    (None, None) => {
                        return Err("reference destination is not declared in the schema");
                    }
                }
            }
            Shape::Attributes(attributes) => {
                let PathStep::Attribute(name) = step else {
                    return Err("a nested object requires an attribute step");
                };
                Self::from_attribute(
                    attributes
                        .get(name)
                        .ok_or("reference destination is not declared in the schema")?,
                )?
            }
            Shape::NestedAttributes(nested) => {
                Self::select_nested(nested.nesting, Shape::Attributes(&nested.attributes), step)?
            }
            Shape::NestedBlock(nested) => {
                Self::select_nested(nested.nesting, Shape::Block(&nested.block), step)?
            }
            Shape::Type(value_type) => {
                Self {
                    shape: Shape::Type(match (value_type, step) {
                        (Type::Object(attributes), PathStep::Attribute(name)) => attributes
                            .get(name)
                            .ok_or("reference destination is not declared in the schema")?,
                        (Type::Map(element), PathStep::Key(_))
                        | (Type::List(element) | Type::Set(element), PathStep::Index(_)) => element,
                        (Type::Tuple(elements), PathStep::Index(index)) => usize::try_from(*index)
                            .ok()
                            .and_then(|index| elements.get(index))
                            .ok_or("reference destination tuple index is out of bounds")?,
                        (Type::Dynamic, _) => {
                            return Err("references cannot traverse unresolved dynamic types");
                        }
                        _ => return Err("reference path step does not match the destination type"),
                    }),
                    sensitive: false,
                    write_only: false,
                }
            }
        };
        Ok(Self {
            sensitive: self.sensitive || selected.sensitive,
            ..selected
        })
    }

    fn from_attribute(attribute: &'schema Attribute) -> TraversalResult<'schema> {
        if attribute.presence == Presence::Computed {
            return Err("a reference cannot target or traverse a computed-only attribute");
        }
        Ok(Self {
            shape: attribute
                .nested
                .as_ref()
                .map_or(Shape::Type(&attribute.value_type), Shape::NestedAttributes),
            sensitive: attribute.sensitive,
            write_only: attribute.write_only,
        })
    }

    fn select_nested(
        nesting: Nesting,
        element: Shape<'schema>,
        step: &PathStep,
    ) -> TraversalResult<'schema> {
        let cursor = Self {
            shape: element,
            sensitive: false,
            write_only: false,
        };
        match (nesting, step) {
            (Nesting::Single | Nesting::Group, _) => cursor.select(step),
            (Nesting::List | Nesting::Set, PathStep::Index(_))
            | (Nesting::Map, PathStep::Key(_)) => Ok(cursor),
            _ => Err("reference path step does not match the destination nesting"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{self, NestingMode};
    use crate::schema::{Documentation, ProviderSchema};

    fn attribute(value_type: Type) -> Attribute {
        Attribute {
            value_type,
            nested: None,
            presence: Presence::Optional,
            sensitive: false,
            write_only: false,
            documentation: Documentation::default(),
        }
    }

    fn block_with(attribute: Attribute) -> Block {
        Block {
            attributes: BTreeMap::from([("argument".into(), attribute)]),
            ..Block::default()
        }
    }

    fn nested_attribute(nesting: Nesting) -> Attribute {
        let attributes = BTreeMap::from([("leaf".into(), attribute(Type::String))]);
        let object = NestedAttributes::object_type_of(&attributes);
        let value_type = match nesting {
            Nesting::Single | Nesting::Group => object,
            Nesting::List => Type::List(Box::new(object)),
            Nesting::Map => Type::Map(Box::new(object)),
            Nesting::Set => Type::Set(Box::new(object)),
        };
        Attribute {
            nested: Some(NestedAttributes {
                attributes,
                nesting,
            }),
            ..attribute(value_type)
        }
    }

    fn nested_path(nesting: Nesting) -> Result<DestinationPath> {
        let mut steps = vec![PathStep::Attribute("argument".into())];
        match nesting {
            Nesting::Single | Nesting::Group => {}
            Nesting::List | Nesting::Set => steps.push(PathStep::Index(0)),
            Nesting::Map => steps.push(PathStep::Key("a.b[0]".into())),
        }
        steps.push(PathStep::Attribute("leaf".into()));
        DestinationPath::try_from(steps)
    }

    #[test]
    fn schema_errors_hide_unregistered_map_keys() -> Result<()> {
        let key = format!("unregistered-map-key-{}", uuid::Uuid::new_v4());
        let mut parent = nested_attribute(Nesting::Map);
        parent
            .nested
            .as_mut()
            .unwrap()
            .attributes
            .get_mut("leaf")
            .unwrap()
            .presence = Presence::Computed;
        let block = block_with(parent);
        let selectors = vec![
            ConfigurationSelector::Field("argument".into()),
            ConfigurationSelector::Field(key.clone()),
            ConfigurationSelector::Field("leaf".into()),
        ];
        let classified_error = DestinationPath::from_selectors(&block, &selectors).unwrap_err();
        let path = DestinationPath::try_from(vec![
            PathStep::Attribute("argument".into()),
            PathStep::Key(key.clone()),
            PathStep::Attribute("leaf".into()),
        ])?;
        let checked_error = block.reference_destination(&path).unwrap_err();
        for error in [classified_error, checked_error] {
            let error = error.to_string();
            assert!(
                error.contains("configuration.argument[<hidden key>].leaf"),
                "{error}"
            );
            assert!(!error.contains(&key), "{error}");
        }
        Ok(())
    }

    #[test]
    fn unclassified_selector_diagnostics_do_not_echo_unknown_fields() -> Result<()> {
        let key = format!("unregistered-selector-{}", uuid::Uuid::new_v4());
        for value_type in [
            Type::Dynamic,
            Type::String,
            Type::List(Box::new(Type::String)),
            Type::Set(Box::new(Type::String)),
            Type::Tuple(vec![Type::String]),
            Type::Object(BTreeMap::new()),
        ] {
            let block = block_with(attribute(value_type));
            let selectors = [
                ConfigurationSelector::Field("argument".into()),
                ConfigurationSelector::Field(key.clone()),
            ];
            let path = DestinationPath::try_from(vec![
                PathStep::Attribute("argument".into()),
                PathStep::Attribute(key.clone()),
            ])?;
            for error in [
                DestinationPath::from_selectors(&block, &selectors).unwrap_err(),
                block.reference_destination(&path).unwrap_err(),
            ] {
                let error = error.to_string();
                assert!(error.contains("configuration.argument"), "{error}");
                assert!(!error.contains(&key), "{error}");
            }
        }
        let error = DestinationPath::from_selectors(
            &Block::default(),
            &[ConfigurationSelector::Field(key.clone())],
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains(&key), "{error}");
        Ok(())
    }

    #[test]
    fn follows_plain_object_map_list_and_heterogeneous_tuple_fields() -> Result<()> {
        let block = block_with(attribute(Type::Object(BTreeMap::from([(
            "a.b".into(),
            Type::List(Box::new(Type::Map(Box::new(Type::Tuple(vec![
                Type::Boolean,
                Type::String,
            ]))))),
        )]))));
        let path = DestinationPath::try_from(vec![
            PathStep::Attribute("argument".into()),
            PathStep::Attribute("a.b".into()),
            PathStep::Index(3),
            PathStep::Key("0".into()),
            PathStep::Index(1),
        ])?;
        assert_eq!(
            block.reference_destination(&path)?.value_type(),
            &Type::String
        );
        for tail in [PathStep::Index(2), PathStep::Key("1".into())] {
            let mut steps = path.steps().to_vec();
            steps.pop();
            steps.push(tail);
            assert!(
                block
                    .reference_destination(&DestinationPath::try_from(steps)?)
                    .is_err()
            );
        }
        let mut wrong_object_selector = path.steps().to_vec();
        wrong_object_selector[1] = PathStep::Key("a.b".into());
        assert!(
            block
                .reference_destination(&DestinationPath::try_from(wrong_object_selector)?)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn follows_schema_nested_attributes_and_blocks_with_each_stable_nesting() -> Result<()> {
        for nesting in [
            Nesting::Single,
            Nesting::Group,
            Nesting::List,
            Nesting::Map,
            Nesting::Set,
        ] {
            let attributes = block_with(nested_attribute(nesting));
            let blocks = Block {
                blocks: BTreeMap::from([(
                    "argument".into(),
                    NestedBlock {
                        block: Block {
                            attributes: BTreeMap::from([("leaf".into(), attribute(Type::String))]),
                            ..Block::default()
                        },
                        nesting,
                        minimum_items: 0,
                        maximum_items: 0,
                    },
                )]),
                ..Block::default()
            };
            let path = nested_path(nesting)?;
            for block in [attributes, blocks] {
                let destination = block.reference_destination(&path)?;
                assert_eq!(destination.value_type(), &Type::String);
                assert_eq!(
                    destination.set(),
                    (nesting == Nesting::Set)
                        .then(|| DestinationPath::attribute("argument"))
                        .as_ref()
                );
                assert!(
                    block
                        .reference_destination(&DestinationPath::attribute("argument"))
                        .is_err()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn refuses_unresolved_dynamic_and_non_scalar_destinations() -> Result<()> {
        let whole = DestinationPath::attribute("argument");
        let element = DestinationPath::try_from(vec![
            PathStep::Attribute("argument".into()),
            PathStep::Index(0),
        ])?;
        let dynamic = block_with(attribute(Type::Dynamic));
        assert!(dynamic.reference_destination(&whole).is_err());
        assert!(dynamic.reference_destination(&element).is_err());
        let set = block_with(attribute(Type::Set(Box::new(Type::String))));
        assert!(set.reference_destination(&whole).is_err());
        assert!(set.reference_destination(&element).is_ok());
        Ok(())
    }

    #[test]
    fn names_the_outermost_set_a_destination_is_in() -> Result<()> {
        let block = block_with(attribute(Type::List(Box::new(Type::Set(Box::new(
            Type::Set(Box::new(Type::String)),
        ))))));
        let steps = vec![
            PathStep::Attribute("argument".into()),
            PathStep::Index(2),
            PathStep::Index(1),
            PathStep::Index(0),
        ];
        let destination =
            block.reference_destination(&DestinationPath::try_from(steps.clone())?)?;
        assert_eq!(
            destination.set(),
            Some(&DestinationPath::try_from(steps[..2].to_vec())?)
        );
        Ok(())
    }

    #[test]
    fn refuses_a_write_only_argument_inside_a_set() -> Result<()> {
        let mut parent = nested_attribute(Nesting::Set);
        if let Some(leaf) = parent
            .nested
            .as_mut()
            .and_then(|nested| nested.attributes.get_mut("leaf"))
        {
            leaf.write_only = true;
        }
        let error = block_with(parent)
            .reference_destination(&nested_path(Nesting::Set)?)
            .unwrap_err()
            .to_string();
        assert!(error.contains("inside a set"), "{error}");
        Ok(())
    }

    #[test]
    fn rejects_computed_and_write_only_ancestors_and_leaves() -> Result<()> {
        let path = nested_path(Nesting::Single)?;
        for presence in [
            Presence::Required,
            Presence::Optional,
            Presence::OptionalComputed,
        ] {
            let mut parent = nested_attribute(Nesting::Single);
            parent.presence = presence;
            assert!(block_with(parent).reference_destination(&path).is_ok());
        }
        for restriction in [Presence::Computed, Presence::Optional] {
            let mut parent = nested_attribute(Nesting::Single);
            parent.presence = restriction;
            parent.write_only = restriction == Presence::Optional;
            assert!(block_with(parent).reference_destination(&path).is_err());

            let mut parent = nested_attribute(Nesting::Single);
            let nested = parent
                .nested
                .as_mut()
                .ok_or_else(|| path.problem("missing test schema"))?;
            let leaf = nested
                .attributes
                .get_mut("leaf")
                .ok_or_else(|| path.problem("missing test leaf"))?;
            leaf.presence = restriction;
            leaf.write_only = restriction == Presence::Optional;
            // A computed leaf cannot be set. A write-only leaf can: it is the
            // destination of a write-only reference.
            assert_eq!(
                block_with(parent).reference_destination(&path).is_ok(),
                restriction == Presence::Optional
            );
        }
        Ok(())
    }

    #[test]
    fn a_write_only_string_leaf_is_a_write_only_destination() -> Result<()> {
        let mut write_only = attribute(Type::String);
        write_only.write_only = true;
        let path = DestinationPath::attribute("argument");
        let destination = block_with(write_only).reference_destination(&path)?;
        assert!(destination.is_write_only());
        assert!(
            !block_with(attribute(Type::String))
                .reference_destination(&path)?
                .is_write_only()
        );
        for value_type in [Type::Number, Type::Boolean] {
            let mut write_only = attribute(value_type);
            write_only.write_only = true;
            let error = block_with(write_only)
                .reference_destination(&path)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("write-only argument takes a string reference"),
                "{error}"
            );
        }
        Ok(())
    }

    #[test]
    fn retains_sensitivity_from_ancestors_without_inheriting_sibling_flags() -> Result<()> {
        let path = nested_path(Nesting::Single)?;
        let mut parent = nested_attribute(Nesting::Single);
        parent.sensitive = true;
        assert!(
            block_with(parent)
                .reference_destination(&path)?
                .is_sensitive()
        );

        let mut parent = nested_attribute(Nesting::Single);
        let nested = parent
            .nested
            .as_mut()
            .ok_or_else(|| path.problem("missing test schema"))?;
        nested.attributes.insert(
            "sibling".into(),
            Attribute {
                sensitive: true,
                ..attribute(Type::String)
            },
        );
        assert!(
            !block_with(parent.clone())
                .reference_destination(&path)?
                .is_sensitive()
        );
        parent
            .nested
            .as_mut()
            .and_then(|nested| nested.attributes.get_mut("leaf"))
            .ok_or_else(|| path.problem("missing test leaf"))?
            .sensitive = true;
        assert!(
            block_with(parent)
                .reference_destination(&path)?
                .is_sensitive()
        );
        Ok(())
    }

    #[test]
    fn ambiguous_and_missing_schema_fields_fail_closed() {
        let path = DestinationPath::attribute("argument");
        let mut block = block_with(attribute(Type::String));
        block.blocks.insert(
            "argument".into(),
            NestedBlock {
                block: Block::default(),
                nesting: Nesting::Single,
                minimum_items: 0,
                maximum_items: 0,
            },
        );
        assert!(block.reference_destination(&path).is_err());
        assert!(Block::default().reference_destination(&path).is_err());
    }

    #[test]
    fn resolved_values_must_match_the_exact_scalar_type() -> Result<()> {
        let path = DestinationPath::attribute("argument");
        for (value_type, value) in [
            (Type::Boolean, Value::Boolean(true)),
            (Type::Number, Value::Number(1.into())),
            (Type::String, Value::String("secret".into())),
        ] {
            let destination =
                block_with(attribute(value_type.clone())).reference_destination(&path)?;
            assert!(destination.accepts(&value));
            assert!(destination.accepts(&Value::typed(value_type, value)));
            for invalid in [
                Value::Null,
                Value::Unknown,
                Value::List(vec![]),
                Value::Object(BTreeMap::new()),
                Value::typed(Type::Dynamic, Value::String("secret".into())),
            ] {
                assert!(!destination.accepts(&invalid));
            }
        }
        let destination = block_with(attribute(Type::String)).reference_destination(&path)?;
        assert!(!destination.accepts(&Value::Number(1.into())));
        assert!(!destination.accepts(&Value::typed(Type::Number, Value::String("secret".into()))));
        Ok(())
    }

    #[test]
    fn protocol_six_nested_computed_flags_survive_implied_type_lowering() -> Result<()> {
        let response = protocol::version6::GetProviderSchemaResponse {
            provider: Some(protocol::version6::Schema {
                block: Some(protocol::version6::Block {
                    attributes: vec![protocol::version6::Attribute {
                        name: "argument".into(),
                        optional: true,
                        nested_type: Some(protocol::version6::Object {
                            nesting: NestingMode::Single as i32,
                            attributes: vec![protocol::version6::Attribute {
                                name: "leaf".into(),
                                r#type: br#""string""#.to_vec(),
                                computed: true,
                                ..Default::default()
                            }],
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let block = ProviderSchema::from_version6(response)?.provider.block;
        let path = nested_path(Nesting::Single)?;
        assert_eq!(
            block.implied_type().at_path(path.steps()),
            Some(Type::String)
        );
        assert!(block.reference_destination(&path).is_err());
        Ok(())
    }
}
