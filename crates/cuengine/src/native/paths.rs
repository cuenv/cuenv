//! CUE path syntax for the path options of a module evaluation, and lookup of
//! a path in an evaluated value.

use rscue_core::{FieldInfo, ValueView, ValueViewExt};

/// One step of a CUE path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selector {
    /// A regular field (`name`, `"quoted-label"`).
    Field(String),
    /// A definition (`#Name`).
    Definition(String),
    /// A hidden field (`_name`).
    Hidden(String),
    /// A list index (`[0]`).
    Index(usize),
}

/// A path as the caller wrote it, with its parsed selectors.
#[derive(Debug, Clone)]
pub(crate) struct CuePath {
    text: String,
    selectors: Vec<Selector>,
}

impl CuePath {
    /// The path as the caller wrote it.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The selectors of the path, outermost first.
    pub(crate) fn selectors(&self) -> &[Selector] {
        &self.selectors
    }

    /// The labels of a path that names regular fields only.
    pub(crate) fn field_labels(&self) -> Vec<&str> {
        self.selectors
            .iter()
            .filter_map(|selector| match selector {
                Selector::Field(label) => Some(label.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// Why a path could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PathError {
    /// The text is not a CUE path.
    #[error("{0}")]
    Invalid(String),
    /// The path is valid but names something other than regular fields.
    #[error("the path names something other than regular fields")]
    NotRegularFields,
}

/// Parses `text` with CUE path syntax: selectors separated by `.`, quoted
/// labels, list indices and definition or hidden labels.
pub(crate) fn parse_path(text: &str) -> Result<CuePath, PathError> {
    let mut reader = Reader::new(text);
    let mut selectors = Vec::new();
    reader.skip_spaces();
    loop {
        selectors.push(reader.selector(selectors.is_empty())?);
        reader.skip_spaces();
        if reader.eof() {
            break;
        }
        if reader.eat('.') {
            reader.skip_spaces();
            if reader.eof() {
                return Err(PathError::Invalid(
                    "expected a label after \".\"".to_owned(),
                ));
            }
            continue;
        }
        if reader.peek() == Some('[') {
            continue;
        }
        return Err(PathError::Invalid(format!(
            "unexpected {:?}",
            reader.peek().unwrap_or(' ')
        )));
    }
    Ok(CuePath {
        text: text.to_owned(),
        selectors,
    })
}

/// Parses `text` and requires it to name regular fields only.
pub(crate) fn parse_field_path(text: &str) -> Result<CuePath, PathError> {
    let path = parse_path(text)?;
    if path
        .selectors
        .iter()
        .all(|selector| matches!(selector, Selector::Field(_)))
    {
        Ok(path)
    } else {
        Err(PathError::NotRegularFields)
    }
}

struct Reader<'text> {
    chars: Vec<char>,
    position: usize,
    text: &'text str,
}

impl<'text> Reader<'text> {
    fn new(text: &'text str) -> Self {
        Self {
            chars: text.chars().collect(),
            position: 0,
            text,
        }
    }

    fn eof(&self) -> bool {
        self.position >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    fn selector(&mut self, first: bool) -> Result<Selector, PathError> {
        match self.peek() {
            Some('"') => self.quoted().map(Selector::Field),
            Some('[') => self.index(),
            Some(character) if is_label_start(character) => {
                let label = self.identifier();
                Ok(classify_identifier(label))
            }
            Some(character) => Err(PathError::Invalid(format!(
                "unexpected {character:?} in {:?}",
                self.text
            ))),
            None if first => Err(PathError::Invalid("the path is empty".to_owned())),
            None => Err(PathError::Invalid("expected a selector".to_owned())),
        }
    }

    fn identifier(&mut self) -> String {
        let start = self.position;
        while self
            .peek()
            .is_some_and(|c| is_label_start(c) || c.is_ascii_digit())
        {
            self.position += 1;
        }
        self.chars[start..self.position].iter().collect()
    }

    fn quoted(&mut self) -> Result<String, PathError> {
        self.position += 1;
        let mut label = String::new();
        loop {
            match self.peek() {
                None => return Err(PathError::Invalid("unterminated quoted label".to_owned())),
                Some('"') => {
                    self.position += 1;
                    return Ok(label);
                }
                Some('\\') => {
                    self.position += 1;
                    let escaped = self.peek().ok_or_else(|| {
                        PathError::Invalid("unterminated quoted label".to_owned())
                    })?;
                    self.position += 1;
                    label.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                }
                Some(character) => {
                    self.position += 1;
                    label.push(character);
                }
            }
        }
    }

    fn index(&mut self) -> Result<Selector, PathError> {
        self.position += 1;
        let start = self.position;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.position += 1;
        }
        let digits: String = self.chars[start..self.position].iter().collect();
        if !self.eat(']') || digits.is_empty() {
            return Err(PathError::Invalid("expected a list index".to_owned()));
        }
        digits
            .parse()
            .map(Selector::Index)
            .map_err(|_| PathError::Invalid("the list index is too large".to_owned()))
    }
}

fn is_label_start(character: char) -> bool {
    character.is_alphabetic() || matches!(character, '_' | '#' | '$')
}

fn classify_identifier(label: String) -> Selector {
    if label.starts_with('#') || label.starts_with("_#") {
        Selector::Definition(label)
    } else if label.starts_with('_') {
        Selector::Hidden(label)
    } else {
        Selector::Field(label)
    }
}

/// What looking a path up in a value found.
pub(crate) enum Lookup<'value> {
    /// The path exists.
    Found(&'value dyn ValueView),
    /// The path does not exist, or only as an optional field.
    Absent,
}

/// Looks `path` up in `value`: regular fields that are declared (an optional
/// field does not exist), definitions, hidden fields and list elements.
pub(crate) fn lookup<'value>(value: &'value dyn ValueView, path: &CuePath) -> Lookup<'value> {
    let mut current = value;
    for selector in path.selectors() {
        match step(current, selector) {
            Some(next) => current = next,
            None => return Lookup::Absent,
        }
    }
    Lookup::Found(current)
}

fn step<'value>(
    value: &'value dyn ValueView,
    selector: &Selector,
) -> Option<&'value dyn ValueView> {
    let value = settled(value);
    match selector {
        Selector::Index(index) => value.list_elem(*index),
        Selector::Field(label) => field(value, label, |info| {
            info.label_kind.is_regular() && !info.is_definition && !info.is_hidden
        }),
        Selector::Definition(label) => field(value, label, |info| info.is_definition),
        Selector::Hidden(label) => field(value, label, |info| info.is_hidden),
    }
}

fn field<'value>(
    value: &'value dyn ValueView,
    label: &str,
    wanted: impl Fn(&FieldInfo) -> bool,
) -> Option<&'value dyn ValueView> {
    value
        .iter_fields()
        .find(|(info, _)| info.label == label && !info.is_optional && wanted(info))
        .map(|(_, child)| child)
}

/// The value a path selects through: a disjunction resolves to its default.
fn settled(value: &dyn ValueView) -> &dyn ValueView {
    value.default_view().unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotted_and_quoted_labels() {
        let path = parse_path("config.\"quoted-label\".items[0]").map_err(|e| format!("{e:?}"));
        let path = path.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            path.selectors(),
            [
                Selector::Field("config".into()),
                Selector::Field("quoted-label".into()),
                Selector::Field("items".into()),
                Selector::Index(0),
            ]
        );
    }

    #[test]
    fn classifies_definitions_and_hidden_labels() {
        assert_eq!(
            parse_path("#Def._hid").map(|p| p.selectors().to_vec()),
            Ok(vec![
                Selector::Definition("#Def".into()),
                Selector::Hidden("_hid".into())
            ])
        );
    }

    #[test]
    fn rejects_malformed_paths() {
        for text in ["", "a..b", "a.", "a[", "a[x]", "\"open", "a b", "1a"] {
            assert!(parse_path(text).is_err(), "{text:?} must not parse");
        }
    }

    #[test]
    fn field_paths_name_regular_fields_only() {
        assert!(parse_field_path("a.b").is_ok());
        assert_eq!(
            parse_field_path("a[0]").err(),
            Some(PathError::NotRegularFields)
        );
        assert_eq!(
            parse_field_path("#A").err(),
            Some(PathError::NotRegularFields)
        );
        assert_eq!(
            parse_field_path("_a").err(),
            Some(PathError::NotRegularFields)
        );
    }
}
