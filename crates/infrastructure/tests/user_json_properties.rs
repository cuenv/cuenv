//! Property tests for how state reads user JSON.
//!
//! Resource state, identity and provider data are user data. Any JSON a user
//! can write must read back as exactly what was written, including objects
//! whose keys `serde_json` uses internally (`$serde_json::private::RawValue`
//! and `$serde_json::private::Number`), and a number that cannot be held
//! exactly must be refused rather than rounded.

use cuenv_infrastructure::state::object::document::StateDocument;
use cuenv_infrastructure::state::object::key::TenantPath;
use cuenv_infrastructure::type_system::{Number, parse_json_preserving_numbers, scan_json_numbers};
use cuenv_infrastructure::{ManagedResource, ResourceAddress, TenantKey};
use proptest::prelude::*;
use serde_json::{Map, Number as JsonNumber, Value};
use std::str::FromStr as _;

/// Keys that collide with serde_json internals are as likely as any other.
fn key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => Just("$serde_json::private::RawValue".to_string()),
        3 => Just("$serde_json::private::Number".to_string()),
        6 => "[a-zA-Z0-9_$:. \"\\\\/-]{0,6}",
        1 => "\\PC{0,4}",
    ]
}

fn scalar() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        // State only ever holds doubles its own parser reads back exactly.
        // The workspace builds serde_json with `float_roundtrip`, so that is
        // every finite double.
        any::<f64>()
            .prop_filter_map("finite", JsonNumber::from_f64)
            .prop_filter("read back exactly", |number| {
                serde_json::from_str::<JsonNumber>(&number.to_string())
                    .ok()
                    .as_ref()
                    == Some(number)
            })
            .prop_map(Value::Number),
        "[a-zA-Z0-9$:\"\\\\ \n\t/-]{0,12}".prop_map(Value::String),
        "\\PC{0,6}".prop_map(Value::String),
        // A string that looks like the number serde_json would hide.
        "[0-9]{1,30}".prop_map(Value::String),
    ]
}

fn json() -> impl Strategy<Value = Value> {
    scalar().prop_recursive(5, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
            prop::collection::btree_map(key(), inner, 0..5)
                .prop_map(|members| Value::Object(members.into_iter().collect::<Map<_, _>>())),
        ]
    })
}

#[cfg(test)]
mod fixtures {
    use super::*;

    pub fn tenant_path() -> TenantPath {
        let tenant = TenantKey::try_new("github.com/acme/infra", "web").expect("a valid tenant");
        TenantPath::try_new(None, "cuenv", &tenant).expect("a valid path")
    }

    pub fn resource(state: Value, identity: Option<Value>) -> ManagedResource {
        ManagedResource {
            address: ResourceAddress::new("example_thing", "main"),
            provider: "example".into(),
            provider_source: "registry.terraform.io/example/example".into(),
            schema_version: 0,
            state,
            private: vec![1, 2, 3],
            dependencies: Vec::new(),
            sensitive_attributes: Vec::new(),
            tainted: false,
            identity,
            serial: 1,
            generation: uuid::Uuid::from_u128(7),
        }
    }
}
use fixtures::{resource, tenant_path};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Whatever JSON a user writes reads back as the same value, in compact and
    /// in pretty form.
    #[test]
    fn user_json_reads_back_unchanged(value in json()) {
        for text in [
            serde_json::to_string(&value).expect("serialises"),
            serde_json::to_string_pretty(&value).expect("serialises"),
        ] {
            let read = parse_json_preserving_numbers(&text, &[]).expect("reads");
            prop_assert_eq!(&read, &value);
        }
    }

    /// Every number of a document is reported, and none is ever rounded.
    #[test]
    fn scanning_finds_each_number_exactly(value in json()) {
        fn count(value: &Value) -> usize {
            match value {
                Value::Number(_) => 1,
                Value::Array(elements) => elements.iter().map(count).sum(),
                Value::Object(members) => members.values().map(count).sum(),
                _ => 0,
            }
        }
        let text = serde_json::to_string(&value).expect("serialises");
        let tokens = scan_json_numbers(&text).expect("scans");
        prop_assert_eq!(tokens.len(), count(&value));
    }

    /// A state document round-trips resource state and identity, whatever
    /// keys they use.
    #[test]
    fn state_documents_round_trip_user_json(state in json(), identity in prop::option::of(json().prop_filter("null identity is absence", |value| !value.is_null()))) {
        let path = tenant_path();
        let original = resource(state, identity);
        let mut document = StateDocument::new(&path, 1);
        document.store(&original).expect("stores");
        let bytes = document.encode().expect("encodes");
        let decoded = StateDocument::decode(&bytes, &path, "state.json").expect("decodes");
        let resources = decoded.resources().expect("records decode");
        prop_assert_eq!(resources, vec![original]);
    }

    /// Decimal text either reads as a value with the same number or is
    /// refused; it is never rounded.
    #[test]
    fn decimals_are_exact_or_refused(
        negative in any::<bool>(),
        whole in "(0|[1-9][0-9]{0,24})",
        fraction in prop::option::of("[0-9]{1,24}"),
        exponent in prop::option::of(-30_i32..30),
    ) {
        let mut text = String::new();
        if negative {
            text.push('-');
        }
        text.push_str(&whole);
        if let Some(fraction) = fraction {
            text.push('.');
            text.push_str(&fraction);
        }
        if let Some(exponent) = exponent {
            text.push('e');
            text.push_str(&exponent.to_string());
        }
        let document = format!(r#"{{"n":[{text}]}}"#);
        if let Ok(read) = parse_json_preserving_numbers(&document, &[]) {
            let number = read["n"][0].as_number().expect("a number").clone();
            let written = Number::from_str(&number.to_string()).expect("a number");
            let original = Number::from_str(&text).expect("a number");
            prop_assert_eq!(written, original);
        }
    }

    /// Reading never panics, whatever the text.
    #[test]
    fn arbitrary_text_never_panics(text in "\\PC{0,64}") {
        let _ = parse_json_preserving_numbers(&text, &[]);
        let _ = scan_json_numbers(&text);
    }
}

#[test]
fn a_user_object_keyed_like_serde_json_internals_survives_a_state_round_trip() {
    let path = tenant_path();
    for key in [
        "$serde_json::private::RawValue",
        "$serde_json::private::Number",
    ] {
        let state = serde_json::json!({ key: "42", "nested": { key: [1, {key: null}] } });
        let original = resource(state.clone(), Some(serde_json::json!({ key: "7" })));
        let mut document = StateDocument::new(&path, 1);
        document.store(&original).expect("stores");
        let decoded = StateDocument::decode(&document.encode().expect("encodes"), &path, "k")
            .expect("decodes");
        let resources = decoded.resources().expect("records decode");
        assert_eq!(resources, vec![original]);
        assert_eq!(resources[0].state, state);
    }
}

/// State written by a cuenv that predates the lossless reader: a document
/// with a reserved-key object, a number beyond 64 bits stored as a string,
/// and fields a newer cuenv adds.
#[test]
fn state_written_by_an_older_cuenv_still_loads() {
    let path = tenant_path();
    let mut document = StateDocument::new(&path, 3);
    let original = resource(
        serde_json::json!({
            "raw": {"$serde_json::private::RawValue": "42"},
            "big": "18446744073709551617",
            "ratio": 0.5,
            "list": [1, -2, 3.25e10]
        }),
        None,
    );
    document.store(&original).expect("stores");
    let mut value = serde_json::to_value(&document).expect("serialises");
    value["futureField"] = serde_json::json!({"kept": true});
    // Written the way an older cuenv wrote it: compact, keys in order.
    let bytes = serde_json::to_vec(&value).expect("serialises");
    let decoded = StateDocument::decode(&bytes, &path, "k").expect("loads");
    assert_eq!(decoded.resources().expect("records decode"), vec![original]);
    assert_eq!(
        decoded.extra["futureField"],
        serde_json::json!({"kept": true})
    );
}

/// Found by the nightly fuzzer: without `float_roundtrip`, `serde_json` parsed
/// the text it wrote for `2150E30` one unit off, so a document that read once
/// no longer read after being written.
#[test]
fn an_exponent_number_reads_again_after_it_is_written() {
    let value = parse_json_preserving_numbers("2150E30", &[]).expect("the number reads");
    let written = serde_json::to_string(&value).expect("a value serialises");
    let again = parse_json_preserving_numbers(&written, &[]).expect("written text reads again");
    assert_eq!(again, value);
}
