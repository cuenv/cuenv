//! The key grammar and the XML bodies of the object-store state backend come
//! from a remote the user does not control. Nothing may panic, and a key that
//! parses must be the canonical spelling of what it names.

#![no_main]

use cuenv_infrastructure::state::object::key::{
    parse_history_serial, parse_marker_key, parse_state_key,
};
use cuenv_infrastructure::state::object::xml::{parse_error, parse_list, percent_decode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = parse_list(text);
    let _ = parse_error(text);
    let _ = percent_decode(text);
    let _ = parse_history_serial("history/", text);

    // The first byte picks a root so both rooted and unrooted keys are covered.
    let (root, key) = match text.split_once('\n') {
        Some((root, key)) if !root.is_empty() => (Some(root), key),
        Some((_, key)) => (None, key),
        None => (None, text),
    };
    if let Some(path) = parse_state_key(root, key) {
        assert_eq!(path.state_key(), key, "a parsed state key is not canonical");
    }
    if let Some((path, identifier)) = parse_marker_key(root, key) {
        assert_eq!(
            path.marker_key(&identifier),
            key,
            "a parsed marker key is not canonical"
        );
    }
});
