//! Declarative motion: a scene of shapes and typed keyframe tracks, evaluated at any moment and
//! baked into plain numbers for the player. The design (one property registry, keys that ease in
//! value space, arc-length paths, staggered repeaters, two-bone reach) follows nakkash; see
//! the crate's third-party notices.
//!
//! Every curve, spring, path and joint is worked out here and nowhere else. The player only
//! draws straight lines between baked numbers, so what [`crate::eyes_temporal`] checks is what the
//! learner sees.

pub mod auto;
pub mod bake;
pub mod easing;
pub mod eval;
pub mod ik;
pub mod path;
pub mod prim3d;
mod prim3d_clip;
mod prim3d_paint;
pub mod scene;
pub mod tracks;

pub use bake::{bake, Film};
pub use auto::{reading_secs, schedule, solve, Beat, Flow, Item, Rect, Slot, Solved, Timeline, Zone};
pub use prim3d::{project_scene, Camera3D, Facet, FacetShape, Model, Prim3D, Role};
pub use prim3d_paint::facet_element;
pub use easing::Easing;
pub use eval::{eval_frame, EvaluatedElement, EvaluatedFrame};
pub use ik::solve_two_bone;
pub use path::PathTable;
pub use scene::{
    Along, Anchor, Element, ElementSpec, Issue, Layout, MoveSpec, ReachFor, RepeatSpec, Scene, SceneSpec, Shape, Step,
    MAX_SECS,
};
pub use tracks::{property_index, Kind, Paint, Property, Swatch, Track, Value, PROPERTIES};
