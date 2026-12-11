//! CUE standard library builtins, validators, and universe functions.
//!
//! Provides a trait-first architecture ([`BuiltinFn`], [`StdlibPackage`],
//! [`StdlibRegistry`]) with [`DefaultStdlibRegistry`] backed by `FxHashMap`
//! for O(1) package and symbol lookups. Builtins implement
//! [`rescue_core::value::ValidatorFn`] and validators implement
//! [`rescue_core::value::ValidatorConstraint`].

pub mod go_time;
pub mod helpers;
pub mod json_fmt;
pub mod pkg;
pub mod traits;
pub mod yaml;

pub use rescue_core;

pub use pkg::list::{is_sorted_with_comparator, sort_with_comparator};
pub use traits::{
    BuiltinFn, BuiltinMode, DefaultStdlibPackage, DefaultStdlibRegistry, FnBuiltin,
    ParameterizedValidatorBuiltin, StdlibMember, StdlibPackage, StdlibRegistry,
    ZeroArgValidatorBuiltin,
};
