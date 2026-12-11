//! Thread-safety regression checks for `cuenv_core::cue` public types.

use cuenv_core::cue::{CueEngineError, InstanceSources, ModuleEvalOptions, ModuleResult};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn cue_public_types_are_send_and_sync() {
    assert_send_sync::<CueEngineError>();
    assert_send_sync::<ModuleEvalOptions>();
    assert_send_sync::<ModuleResult>();
    assert_send_sync::<InstanceSources>();
}
