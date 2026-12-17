//! Provider detection shared by CI execution and generated-file sync.
//!
//! - [`resolve_ci_provider`] - Resolve the CI provider (explicit context file or detection)
//! - [`detect_ci_provider`] - Detect the appropriate CI provider
//! - [`detect_code_owners_provider`] - Detect the appropriate CODEOWNERS provider
//! - [`evaluate_rules_file`] - Evaluate a `.rules.cue` file in isolation

mod detection;
mod rules_eval;

pub use detection::{
    ProviderOptions, detect_ci_provider, detect_code_owners_provider, resolve_ci_provider,
};
pub use rules_eval::evaluate_rules_file;
