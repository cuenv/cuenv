//! No registered secret may survive redaction, whatever the text around it.
//! The fuzzer's bytes are the text; a fixed set of secrets, covering plain,
//! multi-line and escaped forms, is registered once. The registry only grows,
//! so registering per input would slow every later input.

#![no_main]

use cuenv_events::redaction::{redact, register_secrets};
use libfuzzer_sys::fuzz_target;
use std::sync::Once;

const SECRETS: &[&str] = &[
    "hunter2-secret",
    "AKIAIOSFODNN7EXAMPLE",
    "line-one-secret\nline-two-secret",
    "quote\"and\\slash-secret",
    "tab\tseparated-secret",
];

/// Every text a secret can appear as, line by line for multi-line secrets.
const NEEDLES: &[&str] = &[
    "hunter2-secret",
    "AKIAIOSFODNN7EXAMPLE",
    "line-one-secret",
    "line-two-secret",
    "quote\"and\\slash-secret",
    "tab\tseparated-secret",
];

static REGISTER: Once = Once::new();

fuzz_target!(|data: &[u8]| {
    REGISTER.call_once(|| register_secrets(SECRETS.iter().copied()));
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let redacted = redact(text);
    for needle in NEEDLES {
        assert!(
            !redacted.contains(needle),
            "{needle:?} survived redaction of {text:?}: {redacted:?}"
        );
    }
});
