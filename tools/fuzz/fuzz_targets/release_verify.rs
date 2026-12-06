//! `cuenv release verify` reads binaries it did not build: it may refuse any
//! input, but must never panic. The property tests cover what it must refuse.

#![no_main]

use cuenv_release::portable::portability_violations;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    let _ = portability_violations(bytes);
});
