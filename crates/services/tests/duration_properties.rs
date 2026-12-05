//! Property tests for duration parsing, which reads user-written readiness
//! and timeout settings.

use cuenv_services::duration::parse_duration;
use proptest::prelude::*;
use std::time::Duration;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// No text panics the parser.
    #[test]
    fn never_panics(text in "\\PC{0,48}") {
        let _ = parse_duration(&text);
    }

    /// Digit, dot and unit soup, the shapes a typo makes, never panics either.
    #[test]
    fn never_panics_on_near_misses(text in "[0-9.]{0,24}(ms|s|m|min|h|hr)?[0-9.a-z]{0,12}") {
        let _ = parse_duration(&text);
    }

    /// Whole units parse to exactly their length.
    #[test]
    fn whole_units_are_exact(count in 0u32..1_000_000) {
        let count = u64::from(count);
        prop_assert_eq!(parse_duration(&format!("{count}ms")).ok(), Some(Duration::from_millis(count)));
        prop_assert_eq!(parse_duration(&format!("{count}s")).ok(), Some(Duration::from_secs(count)));
        prop_assert_eq!(parse_duration(&format!("{count}m")).ok(), Some(Duration::from_secs(count * 60)));
        prop_assert_eq!(parse_duration(&format!("{count}h")).ok(), Some(Duration::from_secs(count * 3600)));
    }

    /// A compound duration is the sum of its parts.
    #[test]
    fn compound_is_the_sum(hours in 0u32..1000, minutes in 0u32..1000, seconds in 0u32..1000) {
        let expected = Duration::from_secs(u64::from(hours) * 3600 + u64::from(minutes) * 60 + u64::from(seconds));
        prop_assert_eq!(
            parse_duration(&format!("{hours}h{minutes}m{seconds}s")).ok(),
            Some(expected)
        );
    }
}
