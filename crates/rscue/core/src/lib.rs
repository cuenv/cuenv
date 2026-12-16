//! Foundational traits, arenas, interning, diagnostics, numerics, VFS, and
//! value inspection abstractions for the `rscue` CUE evaluator.
//!
//! `rscue-core` favors clean trait-based abstractions with static dispatch
//! (`<T: Trait>` / `impl Trait`) on hot paths and object-safe `dyn Trait`
//! boundaries at cold diagnostic, VFS, and stdlib plugin interfaces.

pub mod arena;
pub mod cancel;
pub mod diag;
#[doc(hidden)]
pub mod encoding;
pub mod intern;
pub mod num;
pub mod rawarg;
mod source;
pub mod span;
pub mod value;
pub mod vfs;

pub use arena::{Arena, Idx, IdxRange, SliceArena, VecArena};
pub use cancel::CancelToken;
pub use diag::{Diagnostic, DiagnosticSink, SecondarySpan, Severity, VecDiagnosticSink};
pub use intern::{FxInterner, Interner, LabelId, LabelKind, PkgId, StrId};
pub use num::{
    CueFloat, CueInt, CueNumber, CueNumericOps, NumericError, NumericOps, parse_cue_float,
    parse_cue_int, parse_cue_number,
};
pub use source::decode_source;
pub use span::{
    DynSourceMap, FileId, InMemorySourceFile, InMemorySourceMap, LineCol, SourceFile, SourceMap,
    Span, Spanned,
};
pub use value::{
    Attr, AttrTarget, BottomData, BottomInfo, BottomKind, BoundOp, DisjunctionVariant, FieldInfo,
    MaterializedList, MaterializedStruct, MaterializedValue, ValidatorConstraint, ValidatorError,
    ValidatorFn, ValueKind, ValueView, ValueViewExt,
};
pub use vfs::{
    DirEntry, FileSystem, MemoryFileSystem, OsFileSystem, VfsError, VfsErrorKind, WildcardDirScan,
    WildcardScanOptions,
};
