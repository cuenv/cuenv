//! CUE lattice evaluator, fixed-point demand-driven unification engine,
//! closedness/cycle/default/bound/comprehension engines, and zero-copy `ValueView`
//! integration for `rscue-export` and `rscue-stdlib`.

pub mod embed;
pub mod engine;
pub mod error;
pub(crate) mod eval_ops;
pub mod graph;
pub mod lattice;
mod match_n;
pub mod session;
pub mod traits;
pub mod value_view;

pub use engine::{CueEvalEngine, EngineState, TagBinding};
pub use error::{BottomPayload, EvalError};
pub use graph::{
    BoundConstraint, BoundData, BoundRhs, BuiltinTarget, CloseMode, ClosedSet, Conjunct,
    ConjunctSource, DisjunctBranch, DisjunctionData, DynamicFieldEntry, EnvFrame, EnvId, EvalArena,
    EvalPackageEntry, EvalState, FieldSlot, ListData, PatternEntry, RegexCache,
    ResolvedImportEntry, SlotSource, StructData, Vertex, VertexId, VertexValue,
    translate_re2_pattern,
};
pub use lattice::{
    CueBoundChecker, CueClosednessPolicy, CueCycleDetector, CueDefaultResolver, CueSubsumer,
    CueUnifier,
};
pub use session::{CueEvaluator, EvalOptions, EvalOutput, EvalSession, RootOverlay};
pub use traits::{
    BoundChecker, ClosednessPolicy, ComprehensionEngine, CycleDetector, DefaultResolver,
    EvalContext, Evaluator, PackageTable, Subsumer, Unifier, UnifyHelper,
};
pub use value_view::{ArenaView, EvalNode, EvalValueView, EvaluatedValue};
