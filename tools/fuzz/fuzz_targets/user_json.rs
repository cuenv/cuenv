//! Resource state, identity and provider data are user data, read by cuenv's
//! own lossless JSON reader rather than by `serde_json`'s structure handling.
//! Nothing may panic; what reads must write back to text that reads as the
//! same value, and a number must never be rounded on the way.

#![no_main]

use cuenv_infrastructure::type_system::{parse_json_preserving_numbers, scan_json_numbers};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let tokens = scan_json_numbers(text);
    let Ok(value) = parse_json_preserving_numbers(text, &[]) else {
        return;
    };
    // Whatever reads exactly has numbers that scan: the counts must agree.
    let scanned = tokens.expect("a document that reads must scan").len();
    assert_eq!(
        scanned,
        count_numbers(&value),
        "a number was lost or invented"
    );

    let written = serde_json::to_string(&value).expect("a value serialises");
    let again = parse_json_preserving_numbers(&written, &[])
        .expect("text written from a value must read again");
    assert_eq!(again, value, "a value changed on a round trip");
});

fn count_numbers(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Number(_) => 1,
        serde_json::Value::Array(elements) => elements.iter().map(count_numbers).sum(),
        serde_json::Value::Object(members) => members.values().map(count_numbers).sum(),
        _ => 0,
    }
}
