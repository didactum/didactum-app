//! The JSON a 3D Stage embed carries. `runtime/src/scene3d.ts` draws any scene in this shape,
//! whoever compiled it.
//!
//! Reading rules for the viewport and for other producers:
//! - `positions` and `normals` are flat `xyz` lists in the pose at rest, wound counter-clockwise
//!   seen from outside. `ao`, when present, holds one value per vertex, 1 for fully lit.
//! - `explode_dir` is how far a part travels when fully exploded: a direction with its length.
//! - Opening the cut moves `slice_plane` from beyond the scene to `offset`. When any part has
//!   `cutaway_group`, only those parts are cut and then faded; otherwise every part is cut.
//! - Shaders take position, normal and ao at locations 0, 1 and 2, and the uniform block in
//!   [`crate::shader3d::Uniform`]. Without shaders a scene is drawn as a flat projection.

use serde::{Deserialize, Serialize};

use super::kinematics::KinematicTrack;

/// Bumped when an existing field changes meaning. New fields are optional and do not bump it.
pub const SCENE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshScene3D {
    #[serde(default = "version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `technical-cutaway`, `editorial-cel`, `white-paper-ink` or `tactile-clay`.
    pub shader: String,
    #[serde(default)]
    pub vertex_glsl: String,
    #[serde(default)]
    pub fragment_glsl: String,
    pub parts: Vec<ScenePart3D>,
    #[serde(default)]
    pub callouts: Vec<Callout3D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_plane: Option<SliceSpec3D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<MeshMetrics3D>,
    pub camera: Camera3D,
}

fn version() -> u32 {
    SCENE_VERSION
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenePart3D {
    pub id: String,
    pub label: String,
    /// `#rrggbb`.
    pub color: String,
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ao: Option<Vec<f32>>,
    pub indices: Vec<u32>,
    #[serde(default)]
    pub explode_dir: [f32; 3],
    #[serde(default)]
    pub cutaway_group: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinematic: Option<KinematicTrack>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Callout3D {
    pub part_id: String,
    pub label: String,
    /// What the part does, shown while it is in focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub anchor: [f32; 3],
    pub camera_eye: [f32; 3],
    pub camera_target: [f32; 3],
    /// How far the cut must be open for this view to be clear, 0 to 1.
    #[serde(default)]
    pub cutaway: f32,
}

/// Keeps the side where `normal · p <= offset`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SliceSpec3D {
    pub normal: [f32; 3],
    /// Where the plane rests once the cut is open.
    pub offset: f32,
    /// How far open the cut starts, 0 to 1. The viewport reads a missing value as 1.
    #[serde(default = "opened")]
    pub open: f32,
}

fn opened() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshMetrics3D {
    pub volume: f32,
    pub surface_area: f32,
    pub units: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Camera3D {
    pub eye: [f32; 3],
    pub target: [f32; 3],
    /// Vertical field of view, in degrees.
    pub fov: f32,
}
