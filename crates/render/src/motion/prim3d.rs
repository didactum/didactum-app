//! Small 3D for lessons: axes, vectors, solids, curves and surfaces seen by one camera, turned
//! into flat facets sorted far to near, and into the elements a motion scene draws. The world has
//! z up, as in a maths book.
use glam::{dvec2, DVec2, DVec3};
use serde::{Deserialize, Serialize};

use super::auto::Rect;
use super::prim3d_clip::{clip, place_labels};
use super::prim3d_paint::Painter;

/// The most points one curve keeps, and the most cells along one side of a surface.
const MAX_POINTS: usize = 160;
const MAX_CELLS: usize = 6;
/// Height of a 3D label, in view units.
pub const LABEL_SIZE: f64 = 14.0;

/// Where the scene is looked at from. Degrees; `yaw` turns about the z axis, `pitch` looks down.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Camera3D {
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    pub perspective: bool,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self { yaw: 35.0, pitch: 22.0, zoom: 1.0, perspective: false }
    }
}

impl Camera3D {
    /// Finite, and within the range that still shows something.
    pub fn sanitized(self) -> Self {
        let or = |v: f64, d: f64| if v.is_finite() { v } else { d };
        Self {
            yaw: or(self.yaw, 35.0).rem_euclid(360.0),
            pitch: or(self.pitch, 22.0).clamp(-89.0, 89.0),
            zoom: or(self.zoom, 1.0).clamp(0.3, 3.0),
            perspective: self.perspective,
        }
    }

    pub fn orbit(self, yaw: f64, pitch: f64) -> Self {
        Self { yaw: self.yaw + yaw, pitch: self.pitch + pitch, ..self }.sanitized()
    }

    /// The world direction that runs right across the screen; square to the eye at every turn.
    pub(super) fn right(self) -> DVec3 {
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        DVec3::new(cy, sy, 0.0)
    }

    /// `(right, up, towards the eye)` of a world point.
    pub fn view(self, p: DVec3) -> DVec3 {
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        let (sp, cp) = self.pitch.to_radians().sin_cos();
        let right = self.right();
        let eye = DVec3::new(sy * cp, -cy * cp, sp);
        DVec3::new(p.dot(right), p.dot(eye.cross(right)), p.dot(eye))
    }

    /// Screen position (y down) and depth (larger is nearer). `far` is the scene's radius.
    pub fn project(self, p: DVec3, far: f64) -> (DVec2, f64) {
        let v = self.view(p);
        let lens = if self.perspective { stand(far) / gap(v.z, far) } else { 1.0 };
        (dvec2(v.x, -v.y) * lens, v.z)
    }

    /// How much wider a ball's outline is than its radius: 1 without a lens.
    pub(super) fn swell(self, center: DVec3, radius: f64, far: f64) -> f64 {
        if !self.perspective {
            return 1.0;
        }
        let d = gap(self.view(center).z, far);
        d / (d * d - radius * radius).max(d * d * 0.25).sqrt()
    }
}

/// How far off the lens stands, for a scene of radius `far`.
fn stand(far: f64) -> f64 {
    4.0 * far.max(1e-6)
}

/// From the lens to something `depth` towards it, never closer than a quarter of the way.
fn gap(depth: f64, far: f64) -> f64 {
    (stand(far) - depth).max(stand(far) * 0.25)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Prim3D {
    Axes3D { len: f64 },
    Vector3D { from: DVec3, to: DVec3 },
    Sphere3D { center: DVec3, radius: f64 },
    Cone3D { base: DVec3, apex: DVec3, radius: f64 },
    Cylinder3D { from: DVec3, to: DVec3, radius: f64 },
    Plane3D { center: DVec3, normal: DVec3, half: f64 },
    ParametricCurve3D { points: Vec<DVec3> },
    /// `cols + 1` points by `rows + 1`, row by row.
    ParametricSurface3D { cols: usize, rows: usize, points: Vec<DVec3> },
    Grid3D { half: f64, step: f64 },
}

impl Prim3D {
    /// A curve sampled from `f` over `t0..=t1`.
    pub fn curve(f: impl Fn(f64) -> DVec3, t0: f64, t1: f64, n: usize) -> Self {
        let n = n.clamp(2, MAX_POINTS);
        let points = (0..n).map(|i| f(t0 + (t1 - t0) * i as f64 / (n - 1) as f64)).collect();
        Self::ParametricCurve3D { points }
    }

    /// A surface sampled from `f` over `u0..=u1` by `v0..=v1`.
    pub fn surface(f: impl Fn(f64, f64) -> DVec3, u: (f64, f64), v: (f64, f64), cells: usize) -> Self {
        let n = cells.clamp(1, MAX_CELLS);
        let at = |(a, b): (f64, f64), i: usize| a + (b - a) * i as f64 / n as f64;
        let points = (0..=n).flat_map(|j| (0..=n).map(move |i| (i, j))).map(|(i, j)| f(at(u, i), at(v, j))).collect();
        Self::ParametricSurface3D { cols: n, rows: n, points }
    }
}

/// What a facet is, so it is painted to suit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Grid,
    Axis,
    Face,
    Edge,
    Vector,
    Curve,
    Label,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FacetShape {
    /// Closed and filled.
    Polygon(Vec<DVec2>),
    /// Open strokes; several are drawn as one path.
    Strokes(Vec<Vec<DVec2>>),
    Arrow(DVec2, DVec2),
    Label(String, DVec2),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Facet {
    /// Index of the primitive it came from.
    pub owner: usize,
    pub shape: FacetShape,
    pub role: Role,
    pub depth: f64,
    /// How lit a face is, `0..=1`; a hidden edge is dim.
    pub shade: f64,
}

/// A primitive and the words beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub prim: Prim3D,
    pub label: Option<String>,
}

/// How far the models reach from the origin.
fn reach(models: &[Model]) -> f64 {
    let mut far: f64 = 1.0;
    let mut see = |p: DVec3, pad: f64| far = far.max(p.length() + pad);
    for m in models {
        match &m.prim {
            Prim3D::Axes3D { len } => see(DVec3::X * *len, 0.0),
            Prim3D::Vector3D { from, to } => [from, to].iter().for_each(|p| see(**p, 0.0)),
            Prim3D::Sphere3D { center, radius } => see(*center, *radius),
            Prim3D::Cone3D { base, apex, radius } => [base, apex].iter().for_each(|p| see(**p, *radius)),
            Prim3D::Cylinder3D { from, to, radius } => [from, to].iter().for_each(|p| see(**p, *radius)),
            Prim3D::Plane3D { center, half, .. } => see(*center, *half),
            Prim3D::ParametricCurve3D { points } | Prim3D::ParametricSurface3D { points, .. } => {
                points.iter().for_each(|p| see(*p, 0.0));
            }
            Prim3D::Grid3D { half, .. } => see(DVec3::X * *half, 0.0),
        }
    }
    far
}

fn points_of(shape: &mut FacetShape) -> Vec<&mut DVec2> {
    match shape {
        FacetShape::Polygon(p) => p.iter_mut().collect(),
        FacetShape::Strokes(s) => s.iter_mut().flatten().collect(),
        FacetShape::Arrow(a, b) => vec![a, b],
        FacetShape::Label(_, p) => vec![p],
    }
}

/// Every model seen by `camera`, fitted into `into`, far to near with labels last. A zoom past
/// 1 fills more than the box and is cut at its edges.
pub fn project_scene(models: &[Model], camera: Camera3D, into: Rect) -> Vec<Facet> {
    let camera = camera.sanitized();
    let mut painter = Painter { camera, far: reach(models), owner: 0, out: Vec::new() };
    for (owner, model) in models.iter().enumerate() {
        painter.owner = owner;
        painter.paint(model);
    }
    let mut facets = painter.out;
    facets.retain_mut(|f| points_of(&mut f.shape).iter().all(|p| p.is_finite()));

    let (mut lo, mut hi) = (DVec2::INFINITY, DVec2::NEG_INFINITY);
    for facet in &mut facets {
        for p in points_of(&mut facet.shape) {
            (lo, hi) = (lo.min(*p), hi.max(*p));
        }
    }
    if facets.is_empty() {
        return facets;
    }
    // Room for labels at the rim.
    let pad = LABEL_SIZE;
    let size = (hi - lo).max(DVec2::splat(1e-6));
    let fit = ((into.w - 2.0 * pad) / size.x).min((into.h - 2.0 * pad) / size.y).max(1e-6) * camera.zoom;
    let [cx, cy] = into.center();
    let mid = (lo + hi) * 0.5;
    for facet in &mut facets {
        for p in points_of(&mut facet.shape) {
            *p = dvec2(cx, cy) + (*p - mid) * fit;
        }
    }
    clip(&mut facets, into);
    facets.sort_by(|a, b| a.depth.total_cmp(&b.depth));
    place_labels(&mut facets, into);
    facets
}
