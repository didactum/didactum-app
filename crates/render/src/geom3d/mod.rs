//! Parametric 3D geometry for cutaways: watertight meshes, a triangle BVH, looping motion, the
//! one-body check, and the scene the Stage viewport draws.
//!
//! Space is right-handed with +Y up; solids of revolution stand on the Y axis.

pub mod bvh;
pub mod connectivity;
pub mod kinematics;
pub mod mesh;
pub mod scene;
