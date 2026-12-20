//! Living Sheet v1 core state crate:
//! - [`log`]: Event-sourced sheet log with separate narration timeline (`timeline_ms`) and
//!   history/fork DAG (`parent_rev`), Lamport+actor CRDT merge, epoch cancellation, and
//!   non-leaking deterministic replay.
//! - [`space`]: Persistent stable `(x, y, scale)` island spatial memory coordinates.
//! - [`signals`]: Distilled behavioral Tier-2 signal atoms (`<= 60 tok/turn`), symmetric
//!   non-pointer parity, and anti-creepy `internal_only: true` formatting.
//! - [`kc`]: Unified open knowledge-component (KC) graph, misconception lifecycle, scaffold
//!   fading (`L0..=L5`), mastered analogy bridges, FSRS-style cold-start retrievability,
//!   contestability, deterministic isomorphic variant templates, and recent-forms anti-rut tracker.

pub mod kc;
pub mod log;
pub mod signals;
pub mod space;

pub use kc::{
    AnalogyBridge, ContestDirection, ContestRecord, EdgeKind, FormHistory, KcContestReceipt,
    KcEdge, KcError, KcGraph, KcInspection, KcNode, LabelSwapGroup, LieSlot, MemoryParams,
    MisconceptionRecord, MisconceptionStage, ParamSpec, ParameterProvenance, RenderedVariant,
    ReviewRating, ScaffoldLevel, VariantTemplate,
};
pub use log::{
    CameraState, EntityState, Epoch, EventId, OpKind, SheetEvent, SheetLog, SheetLogError,
    SheetSnapshot, TruthClass, VisibleBet, VisibleLie,
};
pub use signals::{
    DragSample, InputModality, JitterLevel, Kinematics, PromptSignalBlock, RawTrace, SignalAtom,
    SignalKind, MAX_TURN_TOKENS,
};
pub use space::{IslandCoord, IslandRecord, SpaceError, SpatialAtlas, Viewport};
