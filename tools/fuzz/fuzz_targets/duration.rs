//! Duration strings come from user-written readiness and timeout settings.

#![no_main]

use cuenv_services::duration::parse_duration;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let _ = parse_duration(text);
});
