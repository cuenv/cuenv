//! CUE language versions, ported from Go `cue` v0.18.0's `internal/cueversion`.

use std::cmp::Ordering;

use crate::module::go_quote;
use crate::semver;

/// The CUE language version this build implements (Go `cueversion.LanguageVersion`).
pub const LANGUAGE_VERSION: &str = "v0.18.0";

/// The earliest language version a `module.cue` may declare (Go `EarliestLanguageVersion`).
pub const EARLIEST_LANGUAGE_VERSION: &str = "v0.8.0-alpha.0";

/// Checks that `version` may be declared in a module file (Go `CheckLanguageVersion`).
///
/// # Errors
///
/// Returns an error if check language version fails.
pub fn check_language_version(version: &str) -> Result<&str, String> {
    if semver::canonical(version) != version {
        return Err(format!(
            "language version {} is not canonical (must include major, minor and patch versions)",
            go_quote(version, '"')
        ));
    }
    if semver::compare(version, EARLIEST_LANGUAGE_VERSION) == Ordering::Less {
        return Err(format!(
            "language version {} is too early for module.cue schema (earliest allowed is {EARLIEST_LANGUAGE_VERSION})",
            go_quote(version, '"')
        ));
    }
    if semver::compare(version, LANGUAGE_VERSION) == Ordering::Greater {
        return Err(format!(
            "language version {} may not be after current language version {LANGUAGE_VERSION}",
            go_quote(version, '"')
        ));
    }
    Ok(version)
}
