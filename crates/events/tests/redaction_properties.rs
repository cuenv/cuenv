//! Property tests for global secret redaction.
//!
//! The registry is process-global and only grows, so every property holds
//! for any set of secrets registered earlier in the run, not just the ones a
//! case generated. This file is its own test binary, so no other test shares
//! the registry.

use cuenv_events::redaction::{
    MIN_SECRET_LENGTH, REDACTED_PLACEHOLDER, redact, redact_cow, redact_json_value, register_secret,
};
use proptest::prelude::*;
use std::borrow::Cow;

/// Secrets over an alphabet that cannot be formed by the placeholder text
/// joining its neighbours (no `*` or `_`).
fn secret() -> impl Strategy<Value = String> {
    "[A-Za-z0-9]{4,24}"
}

fn context() -> impl Strategy<Value = String> {
    "[ a-z.,:=/-]{0,16}"
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A registered secret never survives, wherever it sits in the text.
    #[test]
    fn registered_secret_never_survives(
        secret in secret(),
        before in context(),
        after in context(),
    ) {
        register_secret(secret.clone());
        let text = format!("{before}{secret}{after}");
        let redacted = redact(&text);
        prop_assert!(!redacted.contains(&secret), "{redacted:?} still holds {secret:?}");
        prop_assert!(redacted.contains(REDACTED_PLACEHOLDER));
    }

    /// Text that holds no secret is returned borrowed and unchanged.
    #[test]
    fn text_without_secrets_is_untouched(text in "[ a-z.,:=/-]{0,64}") {
        // Secrets are alphanumeric of 4+ chars; lowercase words may still
        // collide with one registered earlier, so only assert when none does.
        let redacted = redact_cow(&text);
        if let Cow::Borrowed(same) = redacted {
            prop_assert_eq!(same, text.as_str());
        } else {
            prop_assert!(redacted.contains(REDACTED_PLACEHOLDER));
        }
    }

    /// Redacting twice gives what redacting once gives.
    #[test]
    fn redaction_is_idempotent(
        secret in secret(),
        before in context(),
        after in context(),
    ) {
        register_secret(secret.clone());
        let once = redact(&format!("{before}{secret}{after}"));
        prop_assert_eq!(redact(&once), once);
    }

    /// Secrets that overlap are covered by the union of their matches.
    #[test]
    fn overlapping_secrets_leave_no_fragment_of_either(
        left in "[A-Za-z0-9]{4,10}",
        shared in "[A-Za-z0-9]{2,6}",
        right in "[A-Za-z0-9]{4,10}",
    ) {
        let first = format!("{left}{shared}");
        let second = format!("{shared}{right}");
        prop_assume!(first.len() >= MIN_SECRET_LENGTH && second.len() >= MIN_SECRET_LENGTH);
        register_secret(first.clone());
        register_secret(second.clone());
        let redacted = redact(&format!("{left}{shared}{right}"));
        prop_assert!(!redacted.contains(&first));
        prop_assert!(!redacted.contains(&second));
        prop_assert_eq!(redacted, REDACTED_PLACEHOLDER.to_string());
    }

    /// No line of a multi-line secret survives, however the text is cut.
    #[test]
    fn multiline_secret_lines_never_survive(
        lines in prop::collection::vec("[A-Za-z0-9+/]{4,32}", 2..6),
    ) {
        let secret = lines.join("\n");
        register_secret(secret.clone());
        for line in &lines {
            let redacted = redact(&format!("out: {line}\n"));
            prop_assert!(!redacted.contains(line.as_str()), "{redacted:?} holds {line:?}");
        }
    }

    /// A secret with characters that are escaped when quoted is hidden in
    /// its debug-quoted and JSON-quoted forms too.
    #[test]
    fn quoted_forms_never_survive(
        head in "[A-Za-z0-9]{3,10}",
        special in prop::sample::select(vec!['"', '\\', '\t', '&', '<', '>']),
        tail in "[A-Za-z0-9]{3,10}",
    ) {
        let secret = format!("{head}{special}{tail}");
        register_secret(secret.clone());

        let debug = format!("{secret:?}");
        let debug = &debug[1..debug.len() - 1];
        prop_assert!(!redact(debug).contains(debug), "debug form leaked: {debug}");

        let json = serde_json::to_string(&secret).expect("a string serialises");
        let json = &json[1..json.len() - 1];
        prop_assert!(!redact(json).contains(json), "json form leaked: {json}");
    }

    /// Structured JSON is redacted by string value, so a secret needing
    /// escapes is hidden where a text search of the serialisation misses it.
    #[test]
    fn json_values_never_leak(
        head in "[A-Za-z0-9]{3,10}",
        special in prop::sample::select(vec!['"', '\\', '\n', '\t']),
        tail in "[A-Za-z0-9]{3,10}",
    ) {
        let secret = format!("{head}{special}{tail}");
        register_secret(secret.clone());
        let mut value = serde_json::json!({
            "key": [format!("x {secret} y"), {"nested": secret.clone()}],
        });
        redact_json_value(&mut value);
        let text = value.to_string();
        let escaped = serde_json::to_string(&secret).expect("a string serialises");
        let escaped = &escaped[1..escaped.len() - 1];
        prop_assert!(!text.contains(escaped), "{text}");
    }
}
