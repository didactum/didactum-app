//! Clay: solids described by distance, so they can melt into each other.
//!
//! The recipe follows Claymation (MIT, (c) 2026 Narinthon Yangngam): blend distance fields with a
//! smooth minimum, mesh the result once, and bake the soft shadow of every crease into its
//! vertices.

pub mod ao;
pub mod ops;
pub mod primitives;
pub mod surface_nets;

pub use ao::{ambient_occlusion, AO_FLOOR};
pub use ops::{Blend, Field};
pub use primitives::Primitive;
pub use surface_nets::{extract, ClayMesh, DEFAULT_RESOLUTION, MAX_RESOLUTION};

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SdfError {
    #[error("the shape is empty")]
    Empty,
    #[error("a size or position is not a usable number")]
    BadNumber,
}
