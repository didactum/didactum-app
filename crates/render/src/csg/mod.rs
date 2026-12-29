//! Solid modelling on closed triangle meshes: booleans, plane cuts and measurement.
//!
//! The approach follows Crater (MIT, (c) 2026 Uverse): decide with exact predicates, share every
//! new vertex between the faces that meet there, and choose faces by topology. Rounding can move a
//! vertex by an ulp, but it can never open a crack, because no two faces compute the same vertex
//! twice.

pub mod boolean;
pub mod measure;
pub mod mesh;
mod planar;
pub mod predicates;
pub mod slicer;

pub use boolean::{boolean, difference, intersection, union, BoolOp};
pub use measure::{measure_mesh, MeshMeasure};
pub use mesh::{Mesh, Topology};
pub use slicer::{PreparedPlaneSlicer, SlicedSolid};

use thiserror::Error;

/// The most triangles one solid may have, before or after an operation.
pub const MAX_TRIANGLES: usize = 40_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CsgError {
    #[error("the solid is not a closed surface")]
    NotClosed,
    #[error("the solid has too many faces ({0})")]
    TooDetailed(usize),
    #[error("a size or position is not a usable number")]
    BadNumber,
    #[error("the cut direction has no length")]
    NoDirection,
    #[error("the surfaces could not be separated cleanly")]
    Unresolved,
}
