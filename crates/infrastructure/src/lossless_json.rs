//! A strict JSON reader that keeps every number's exact spelling.
//!
//! State and provider data are user data: object keys and strings can be
//! anything, including the keys `serde_json` uses internally for its
//! `RawValue` and arbitrary-precision numbers. Reading that data through
//! `serde_json::value::RawValue` ties its behaviour to those private keys
//! (RUSTSEC-2026-0649 and RUSTSEC-2026-0650 are about exactly that), so this
//! module reads the text itself and never lets `serde_json` interpret
//! structure. Strings are still decoded by `serde_json`, which owns the
//! escape and surrogate rules, but only as plain strings.
//!
//! The grammar is RFC 8259, the same one `serde_json` accepts, with two extra
//! refusals that state storage relies on: an object with a repeated key, and
//! nesting beyond [`MAXIMUM_DEPTH`]. Errors name a category and a position,
//! never a value, because the input can hold secrets.

use std::collections::BTreeMap;
use std::fmt;

/// Containers may nest this deep; a value at this depth is refused.
pub const MAXIMUM_DEPTH: usize = 128;

/// A JSON value with numbers kept as the text they were written with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node<'text> {
    Null,
    Bool(bool),
    /// The exact numeric literal, as written.
    Number(&'text str),
    String(String),
    Array(Vec<Self>),
    /// Members by name; a repeated name is a [`Problem::DuplicateKey`].
    Object(BTreeMap<String, Self>),
}

/// What was wrong with the text, without any of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Syntax,
    UnexpectedEnd,
    TooDeep,
    DuplicateKey,
}

/// A refused document: the kind of problem and where it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonError {
    pub problem: Problem,
    pub line: usize,
    pub column: usize,
}

impl JsonError {
    /// The category of the problem, safe to show.
    pub fn category(&self) -> &'static str {
        match self.problem {
            Problem::Syntax => "syntax error",
            Problem::UnexpectedEnd => "unexpected end",
            Problem::TooDeep => "nesting is too deep",
            Problem::DuplicateKey => "duplicate object key",
        }
    }

    /// Category and position, the way `describe_json_error` reports them.
    pub fn describe(&self) -> String {
        format!(
            "{} at line {}, column {}",
            self.category(),
            self.line,
            self.column
        )
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.describe())
    }
}

impl std::error::Error for JsonError {}

/// Read one JSON document.
///
/// # Errors
/// Returns a value-free error for malformed JSON, a repeated object key, or
/// nesting deeper than [`MAXIMUM_DEPTH`].
pub fn parse(text: &str) -> Result<Node<'_>, JsonError> {
    let mut parser = Parser { text, at: 0 };
    let node = parser.value(0)?;
    parser.skip_whitespace();
    if parser.at != text.len() {
        return Err(parser.error(Problem::Syntax));
    }
    Ok(node)
}

/// [`parse`] for bytes that may not be UTF-8.
///
/// # Errors
/// As [`parse`], and for bytes that are not UTF-8.
pub fn parse_bytes(bytes: &[u8]) -> Result<Node<'_>, JsonError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => parse(text),
        Err(invalid) => Err(position_error(
            bytes,
            invalid.valid_up_to(),
            Problem::Syntax,
        )),
    }
}

fn position_error(bytes: &[u8], at: usize, problem: Problem) -> JsonError {
    let before = &bytes[..at.min(bytes.len())];
    let line = before.split(|byte| *byte == b'\n').count();
    let line_start = before
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    JsonError {
        problem,
        line,
        column: before.len() - line_start + 1,
    }
}

struct Parser<'text> {
    text: &'text str,
    at: usize,
}

impl<'text> Parser<'text> {
    fn error(&self, problem: Problem) -> JsonError {
        position_error(self.text.as_bytes(), self.at, problem)
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), JsonError> {
        match self.peek() {
            Some(found) if found == byte => {
                self.at += 1;
                Ok(())
            }
            Some(_) => Err(self.error(Problem::Syntax)),
            None => Err(self.error(Problem::UnexpectedEnd)),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Node<'text>, JsonError> {
        if depth >= MAXIMUM_DEPTH {
            return Err(self.error(Problem::TooDeep));
        }
        self.skip_whitespace();
        match self.peek() {
            None => Err(self.error(Problem::UnexpectedEnd)),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Node::String),
            Some(b'-' | b'0'..=b'9') => self.number().map(Node::Number),
            Some(b't') => self.literal("true", Node::Bool(true)),
            Some(b'f') => self.literal("false", Node::Bool(false)),
            Some(b'n') => self.literal("null", Node::Null),
            Some(_) => Err(self.error(Problem::Syntax)),
        }
    }

    fn literal(&mut self, word: &str, node: Node<'text>) -> Result<Node<'text>, JsonError> {
        let rest = &self.text.as_bytes()[self.at..];
        if rest.starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(node)
        } else if word.as_bytes().starts_with(rest) {
            self.at = self.text.len();
            Err(self.error(Problem::UnexpectedEnd))
        } else {
            Err(self.error(Problem::Syntax))
        }
    }

    fn object(&mut self, depth: usize) -> Result<Node<'text>, JsonError> {
        self.expect(b'{')?;
        let mut members = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Node::Object(members));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error(if self.peek().is_none() {
                    Problem::UnexpectedEnd
                } else {
                    Problem::Syntax
                }));
            }
            let key_at = self.at;
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            let value = self.value(depth + 1)?;
            if members.insert(key, value).is_some() {
                self.at = key_at;
                return Err(self.error(Problem::DuplicateKey));
            }
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Node::Object(members));
                }
                Some(_) => return Err(self.error(Problem::Syntax)),
                None => return Err(self.error(Problem::UnexpectedEnd)),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Node<'text>, JsonError> {
        self.expect(b'[')?;
        let mut elements = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Node::Array(elements));
        }
        loop {
            elements.push(self.value(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Node::Array(elements));
                }
                Some(_) => return Err(self.error(Problem::Syntax)),
                None => return Err(self.error(Problem::UnexpectedEnd)),
            }
        }
    }

    /// A string token. Escapes are decoded by `serde_json` as a plain string,
    /// which keeps its rules for `\u` escapes and surrogate pairs.
    fn string(&mut self) -> Result<String, JsonError> {
        let start = self.at;
        self.expect(b'"')?;
        let bytes = self.text.as_bytes();
        let mut escaped = false;
        loop {
            match bytes.get(self.at).copied() {
                None => return Err(self.error(Problem::UnexpectedEnd)),
                Some(b'"') => break,
                Some(b'\\') => {
                    escaped = true;
                    self.at += 1;
                    if self.at >= bytes.len() {
                        return Err(self.error(Problem::UnexpectedEnd));
                    }
                    self.at += 1;
                }
                Some(byte) if byte < 0x20 => return Err(self.error(Problem::Syntax)),
                Some(_) => self.at += 1,
            }
        }
        self.at += 1;
        if escaped {
            serde_json::from_str::<String>(&self.text[start..self.at]).map_err(|_| {
                self.at = start;
                self.error(Problem::Syntax)
            })
        } else {
            Ok(self.text[start + 1..self.at - 1].to_string())
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Result<&'text str, JsonError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.at += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(self.error(Problem::Syntax));
                }
            }
            Some(b'1'..=b'9') => {
                self.digits();
            }
            Some(_) => return Err(self.error(Problem::Syntax)),
            None => return Err(self.error(Problem::UnexpectedEnd)),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return Err(self.error(self.missing_digit()));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return Err(self.error(self.missing_digit()));
            }
        }
        Ok(&self.text[start..self.at])
    }

    fn missing_digit(&self) -> Problem {
        if self.peek().is_none() {
            Problem::UnexpectedEnd
        } else {
            Problem::Syntax
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Node<'_> {
        parse(text).unwrap_or_else(|error| panic!("{text:?}: {error}"))
    }

    #[test]
    fn keeps_number_spelling_and_structure() {
        let node = ok(
            r#" {"b":[1,2.50,-0,1e400,18446744073709551617],"a":"x\u00e9\n","n":null,"t":true} "#,
        );
        let Node::Object(members) = node else {
            panic!("not an object")
        };
        assert_eq!(
            members.keys().map(String::as_str).collect::<Vec<_>>(),
            ["a", "b", "n", "t"]
        );
        assert_eq!(members["a"], Node::String("x\u{e9}\n".into()));
        assert_eq!(
            members["b"],
            Node::Array(vec![
                Node::Number("1"),
                Node::Number("2.50"),
                Node::Number("-0"),
                Node::Number("1e400"),
                Node::Number("18446744073709551617"),
            ])
        );
    }

    #[test]
    fn reserved_serde_json_keys_are_ordinary_members() {
        for key in [
            "$serde_json::private::RawValue",
            "$serde_json::private::Number",
        ] {
            let text = format!(r#"{{"{key}":"42"}}"#);
            let Node::Object(members) = ok(&text) else {
                panic!("not an object")
            };
            assert_eq!(members[key], Node::String("42".into()));
        }
    }

    #[test]
    fn refuses_what_serde_json_refuses() {
        for text in [
            "",
            " ",
            "{",
            "[",
            "[1,]",
            "[,1]",
            "{\"a\":1,}",
            "{,}",
            "{\"a\"}",
            "01",
            "-",
            "-a",
            "1.",
            ".5",
            "1e",
            "1e+",
            "+1",
            "nul",
            "nulll",
            "truefalse",
            "'a'",
            "\"a",
            "\"a\nb\"",
            "\"\\x\"",
            "\"\\ud800\"",
            "\"\\udc00\"",
            "\"\\u12\"",
            "[1] 2",
            "NaN",
            "Infinity",
            "[1 2]",
            "{\"a\":1 \"b\":2}",
        ] {
            assert!(parse(text).is_err(), "accepted {text:?}");
            assert!(
                serde_json::from_str::<serde_json::Value>(text).is_err(),
                "serde_json accepts {text:?}"
            );
        }
    }

    #[test]
    fn refuses_a_number_as_an_object_key() {
        let text = format!("{}1:2{}", '{', '}');
        assert!(parse(&text).is_err());
        assert!(serde_json::from_str::<serde_json::Value>(&text).is_err());
    }

    #[test]
    fn refuses_duplicate_keys_nested_or_not() {
        for text in [r#"{"a":1,"a":2}"#, r#"[{"x":{"a":1,"b":2,"a":3}}]"#] {
            assert_eq!(
                parse(text).unwrap_err().problem,
                Problem::DuplicateKey,
                "{text}"
            );
        }
    }

    #[test]
    fn refuses_excess_depth_without_overflowing_the_stack() {
        let deep = format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000));
        assert_eq!(parse(&deep).unwrap_err().problem, Problem::TooDeep);
        let edge = format!(
            "{}1{}",
            "[".repeat(MAXIMUM_DEPTH - 1),
            "]".repeat(MAXIMUM_DEPTH - 1)
        );
        assert!(parse(&edge).is_ok());
        let over = format!(
            "{}1{}",
            "[".repeat(MAXIMUM_DEPTH),
            "]".repeat(MAXIMUM_DEPTH)
        );
        assert_eq!(parse(&over).unwrap_err().problem, Problem::TooDeep);
    }

    #[test]
    fn errors_name_a_position_and_never_the_input() {
        let error = parse("{\n  \"secret-key\": tru}").unwrap_err();
        assert_eq!(error.line, 2);
        assert!(!error.describe().contains("secret"));
        let error = parse(r#"{"secret":1,"secret":2}"#).unwrap_err();
        assert!(!error.describe().contains("secret"));
    }

    mod against_serde_json {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(4096))]

            /// The reader accepts exactly what serde_json accepts, apart from
            /// the two refusals it adds on purpose. (The alphabet has no `$`,
            /// so serde_json's private keys cannot appear.)
            #[test]
            fn agrees_with_serde_json_on_json_shaped_text(
                text in "[ \t\n\r{}\\[\\]:,\"\\\\0-9a-fA-Feulnrst.+-]{0,28}",
            ) {
                let ours = parse(&text);
                let theirs = serde_json::from_str::<serde_json::Value>(&text);
                match (&ours, &theirs) {
                    (Ok(_), Ok(_)) | (Err(_), Err(_)) => {}
                    (Err(error), Ok(_)) => prop_assert!(
                        matches!(error.problem, Problem::DuplicateKey | Problem::TooDeep),
                        "refused {text:?}: {error}"
                    ),
                    (Ok(_), Err(error)) => prop_assert!(false, "accepted {text:?}: {error}"),
                }
            }

            /// Reading arbitrary bytes never panics.
            #[test]
            fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
                let _ = parse_bytes(&bytes);
            }
        }
    }

    #[test]
    fn invalid_utf8_is_a_syntax_error() {
        assert_eq!(
            parse_bytes(b"[\"\xff\"]").unwrap_err().problem,
            Problem::Syntax
        );
    }
}
