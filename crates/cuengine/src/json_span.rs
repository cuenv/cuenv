//! Locate the exact text of members of a JSON object without interpreting it.
//!
//! The Go bridge exports user data as JSON, and some callers need a value's
//! exact spelling (a decimal that does not fit an `f64`). `serde_json` can
//! hand out raw text only through `RawValue`, whose behaviour is tied to
//! private object keys (RUSTSEC-2026-0649, RUSTSEC-2026-0650) and which makes
//! plain `serde_json::Value` mistake an object keyed
//! `$serde_json::private::RawValue` for a number. This scanner finds member
//! boundaries itself, so no user key or value is ever special.
//!
//! It is for text that has already been read successfully by a real JSON
//! parser, so it does not validate. It never panics on any input: malformed
//! text yields `None`.

/// The members of the object `object` as `(key, value text)` pairs, in order.
/// `None` when the text is not an object this scanner can walk.
pub fn members(object: &str) -> Option<Vec<(String, &str)>> {
    let mut scanner = Scanner {
        text: object,
        at: 0,
    };
    let mut found = Vec::new();
    scanner.walk(|key, value| {
        found.push((key, value));
        true
    })?;
    Some(found)
}

/// The text of the first member named `name` of the object `object`.
pub fn member<'text>(object: &'text str, name: &str) -> Option<&'text str> {
    let mut scanner = Scanner {
        text: object,
        at: 0,
    };
    let mut found = None;
    scanner.walk(|key, value| {
        if key == name {
            found = Some(value);
            false
        } else {
            true
        }
    })?;
    found
}

/// Whether `text` is exactly one JSON number (RFC 8259), with no whitespace.
pub fn is_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |at: usize| {
        bytes[at..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut at = usize::from(bytes.first() == Some(&b'-'));
    match bytes.get(at) {
        Some(b'0') => at += 1,
        Some(b'1'..=b'9') => at += digits(at),
        _ => return false,
    }
    if bytes.get(at) == Some(&b'.') {
        let count = digits(at + 1);
        if count == 0 {
            return false;
        }
        at += 1 + count;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        at += 1;
        if matches!(bytes.get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        let count = digits(at);
        if count == 0 {
            return false;
        }
        at += count;
    }
    at == bytes.len()
}

struct Scanner<'text> {
    text: &'text str,
    at: usize,
}

impl<'text> Scanner<'text> {
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
    }

    /// Call `visit` for each member until it returns `false`.
    fn walk(&mut self, mut visit: impl FnMut(String, &'text str) -> bool) -> Option<()> {
        self.skip_whitespace();
        if self.byte()? != b'{' {
            return None;
        }
        self.at += 1;
        loop {
            self.skip_whitespace();
            match self.byte()? {
                b'}' => return Some(()),
                b'"' => {}
                _ => return None,
            }
            let key = self.string()?;
            self.skip_whitespace();
            if self.byte()? != b':' {
                return None;
            }
            self.at += 1;
            self.skip_whitespace();
            let start = self.at;
            self.skip_value()?;
            let value = self.text.get(start..self.at)?;
            if !visit(key, value) {
                return Some(());
            }
            self.skip_whitespace();
            match self.byte()? {
                b',' => self.at += 1,
                b'}' => return Some(()),
                _ => return None,
            }
        }
    }

    /// A string token at the cursor, decoded.
    fn string(&mut self) -> Option<String> {
        let start = self.at;
        self.skip_string()?;
        let token = self.text.get(start..self.at)?;
        let inner = token.get(1..token.len() - 1)?;
        if inner.contains('\\') {
            serde_json::from_str::<String>(token).ok()
        } else {
            Some(inner.to_string())
        }
    }

    fn skip_string(&mut self) -> Option<()> {
        if self.byte()? != b'"' {
            return None;
        }
        self.at += 1;
        loop {
            match self.byte()? {
                b'"' => {
                    self.at += 1;
                    return Some(());
                }
                b'\\' => self.at += 2,
                _ => self.at += 1,
            }
        }
    }

    /// Move past one value: a string, a container or a bare token.
    fn skip_value(&mut self) -> Option<()> {
        match self.byte()? {
            b'"' => self.skip_string(),
            b'{' | b'[' => {
                let mut depth = 0_usize;
                loop {
                    match self.byte()? {
                        b'"' => self.skip_string()?,
                        b'{' | b'[' => {
                            depth += 1;
                            self.at += 1;
                        }
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            self.at += 1;
                            if depth == 0 {
                                return Some(());
                            }
                        }
                        _ => self.at += 1,
                    }
                }
            }
            _ => {
                let start = self.at;
                while !matches!(
                    self.byte(),
                    None | Some(b',' | b'}' | b']' | b' ' | b'\n' | b'\t' | b'\r')
                ) {
                    self.at += 1;
                }
                (self.at > start).then_some(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn numbers_follow_the_json_grammar() {
        for good in [
            "0",
            "-0",
            "7",
            "-12",
            "1.5",
            "0.25e3",
            "1E+9",
            "9007199254740993.1234567890123456789",
            "1e-7",
        ] {
            assert!(is_number(good), "{good}");
            assert!(
                serde_json::from_str::<serde_json::Number>(good).is_ok(),
                "{good}"
            );
        }
        for bad in [
            "", "-", "01", "1.", ".5", "1e", "1e+", "+1", "1 ", " 1", "NaN", "1.5.2", "0x1", "--1",
            "1e5.5", "true",
        ] {
            assert!(!is_number(bad), "{bad}");
        }
    }

    #[test]
    fn finds_member_text_exactly() {
        let text = r#" {"a": 1.50 , "b":{"c":[1,"x\"}"],"d":null},"e":"sé","f":-0e5} "#;
        let found = members(text).expect("walks");
        assert_eq!(
            found,
            vec![
                ("a".to_string(), "1.50"),
                ("b".to_string(), r#"{"c":[1,"x\"}"],"d":null}"#),
                ("e".to_string(), r#""sé""#),
                ("f".to_string(), "-0e5"),
            ]
        );
        assert_eq!(member(text, "f"), Some("-0e5"));
        assert_eq!(member(text, "zz"), None);
    }

    #[test]
    fn keys_named_like_serde_json_internals_are_ordinary() {
        let text =
            r#"{"$serde_json::private::RawValue":"42","$serde_json::private::Number":1.000}"#;
        assert_eq!(
            member(text, "$serde_json::private::RawValue"),
            Some(r#""42""#)
        );
        assert_eq!(member(text, "$serde_json::private::Number"), Some("1.000"));
    }

    #[test]
    fn keeps_a_decimal_that_does_not_fit_a_float() {
        let text = r#"{"n":9007199254740993.1234567890123456789}"#;
        assert_eq!(
            member(text, "n"),
            Some("9007199254740993.1234567890123456789")
        );
    }

    #[test]
    fn malformed_text_is_none_and_never_panics() {
        for text in [
            "",
            "[",
            "{",
            r#"{"a""#,
            r#"{"a":"#,
            r#"{"a":[}"#,
            r#"{"a" 1}"#,
            r#"{"a":"\"#,
        ] {
            assert!(members(text).is_none(), "walked {text:?}");
        }
    }

    #[test]
    fn a_number_as_a_key_is_none() {
        let text = format!("{}1:2{}", '{', '}');
        assert!(members(&text).is_none());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        /// Any object serde_json writes is split into the members it holds, and
        /// each member's text reads back as that member.
        #[test]
        fn splits_what_serde_json_writes(
            members_in in prop::collection::btree_map(
                prop_oneof![
                    3 => Just("$serde_json::private::RawValue".to_string()),
                    6 => "[a-z\"\\\\ {}\\[\\],:]{0,6}",
                ],
                (any::<i64>(), "[a-z\"\\\\ {}\\[\\],:]{0,8}", any::<bool>()),
                0..6,
            ),
        ) {
            let object: serde_json::Map<String, serde_json::Value> = members_in
                .iter()
                .map(|(key, (number, text, flag))| {
                    (key.clone(), serde_json::json!({"n": number, "s": text, "f": flag, "l": [number, text]}))
                })
                .collect();
            let text = serde_json::to_string(&object).expect("serialises");
            let found = members(&text).expect("walks");
            prop_assert_eq!(found.len(), object.len());
            for (key, value_text) in found {
                let value: serde_json::Value = serde_json::from_str(value_text).expect("a member is JSON");
                prop_assert_eq!(&value, &object[&key]);
            }
        }

        /// No text panics the scanner.
        #[test]
        fn arbitrary_text_never_panics(text in "\\PC{0,48}") {
            let _ = members(&text);
            let _ = member(&text, "a");
        }
    }
}
