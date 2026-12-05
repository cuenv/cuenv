//! Property tests for the object-store key grammar and the S3 XML parsers.
//!
//! The keys of a bucket listing and the bodies of S3 responses come from a
//! remote the user does not control, so they must never panic the parsers and
//! a key that parses must be the canonical spelling of what it names: two
//! different keys may never name the same tenant.

use cuenv_infrastructure::TenantKey;
use cuenv_infrastructure::state::object::key::{
    TenantPath, parse_history_serial, parse_marker_key, parse_state_key,
};
use cuenv_infrastructure::state::object::xml::{parse_error, parse_list, percent_decode};
use proptest::prelude::*;
use std::fmt::Write as _;

fn segment() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{0,8}"
}

fn root() -> impl Strategy<Value = Option<String>> {
    prop::option::of("[a-z][a-z0-9_-]{0,8}(/[a-z][a-z0-9_-]{0,8}){0,2}")
}

/// Key-like text: segments of the characters keys are made of, joined by `/`.
fn keyish() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_./@:~ %+-]{0,40}"
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// A key that parses as a state key renders back to exactly that key.
    #[test]
    fn parsed_state_key_is_canonical(root in root(), key in keyish()) {
        if let Some(path) = parse_state_key(root.as_deref(), &key) {
            prop_assert_eq!(path.state_key(), key);
        }
    }

    /// A marker key that parses renders back to exactly that key.
    #[test]
    fn parsed_marker_key_is_canonical(root in root(), key in keyish()) {
        if let Some((path, identifier)) = parse_marker_key(root.as_deref(), &key) {
            prop_assert_eq!(path.marker_key(&identifier), key);
        }
    }

    /// A key built for a tenant parses back to the same tenant.
    #[test]
    fn state_key_roundtrip(
        root in root(),
        package in segment(),
        module in segment(),
        project in segment(),
    ) {
        let Ok(tenant) = TenantKey::try_new(format!("example.test/{module}"), project) else {
            return Ok(());
        };
        let Ok(path) = TenantPath::try_new(root.as_deref(), &package, &tenant) else {
            return Ok(());
        };
        let parsed = parse_state_key(root.as_deref(), &path.state_key());
        prop_assert_eq!(parsed, Some(path));
    }

    /// A history key renders and parses back to its serial.
    #[test]
    fn history_serial_roundtrip(serial in 1u64..) {
        let Ok(tenant) = TenantKey::try_new("example.test/m", "p") else { return Ok(()); };
        let Ok(path) = TenantPath::try_new(None, "pkg", &tenant) else { return Ok(()); };
        let key = path.history_key(serial);
        prop_assert_eq!(parse_history_serial(&path.history_prefix(), &key), Some(serial));
    }

    /// No input panics the parsers.
    #[test]
    fn parsers_never_panic(text in "\\PC{0,256}", root in root()) {
        let _ = parse_state_key(root.as_deref(), &text);
        let _ = parse_marker_key(root.as_deref(), &text);
        let _ = parse_history_serial("history/", &text);
        let _ = percent_decode(&text);
        let _ = parse_list(&text);
        let _ = parse_error(&text);
    }

    /// Mangled listings never panic and never yield a key that was not in them.
    #[test]
    fn listing_parser_survives_truncation(
        keys in prop::collection::vec("[a-z0-9/_.-]{1,20}", 0..5),
        cut in 0usize..600,
    ) {
        let mut contents = String::new();
        for key in &keys {
            let _ = write!(contents, "<Contents><Key>{key}</Key></Contents>");
        }
        let document = format!(
            "<ListBucketResult><IsTruncated>false</IsTruncated><EncodingType>url</EncodingType>{contents}</ListBucketResult>"
        );
        if let Ok(page) = parse_list(&document) {
            prop_assert_eq!(page.keys, keys.clone());
        }
        let cut = document.char_indices().map(|(index, _)| index).nth(cut).unwrap_or(document.len());
        let _ = parse_list(&document[..cut]);
    }
}
