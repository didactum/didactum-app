//! Compiles a described assembly into a 3D scene that opens up: meshes, motion, the cut, where
//! parts go when it is pulled apart, and a clear view of every part.

use glam::{Quat, Vec2, Vec3};

use crate::geom3d::bvh::{centroid, Bvh, Hit};
use crate::geom3d::connectivity::{disconnected, Body, DisconnectedPart};
use crate::geom3d::kinematics::{solve, MotionSpec};
use crate::geom3d::mesh::{Aabb, Mesh};
use crate::geom3d::scene::{Callout3D, Camera3D, MeshScene3D, ScenePart3D, SliceSpec3D, SCENE_VERSION};
use crate::shader3d::Look;
use crate::{RenderError, RenderResult};

pub const MAX_PARTS: usize = 24;
/// What one scene may weigh: about 300 KB of JSON.
pub const MAX_VERTICES: usize = 8_000;
const MAX_COPIES: usize = 48;
const FOV: f32 = 32.0;
/// How open the cut is when the plane has arrived and the cut parts have not begun to fade.
pub const CUT_OPEN: f32 = 0.75;

/// Lengths are full sizes, except radii.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Box { size: Vec3 },
    Sphere { radii: Vec3 },
    Cylinder { r: f32, h: f32 },
    /// `top` 0 comes to a point.
    Cone { r: f32, top: f32, h: f32 },
    Tube { r: f32, inner: f32, h: f32 },
    Torus { r: f32, pipe: f32 },
    /// `(radius, y)` outline turned around Y.
    Lathe { outline: Vec<Vec2> },
    /// `(x, y)` outline given depth along Z.
    Extrude { outline: Vec<Vec2>, depth: f32 },
    Gear { teeth: usize, r: f32, bore: f32, h: f32 },
}

impl Shape {
    fn mesh(&self, segments: usize) -> Option<Mesh> {
        Some(match self {
            Self::Box { size } => Mesh::cuboid(*size),
            Self::Sphere { radii } => Mesh::ellipsoid(*radii, segments),
            Self::Cylinder { r, h } => Mesh::cylinder(*r, *h, segments),
            Self::Cone { r, top, h } => Mesh::frustum(*r, *top, *h, segments),
            Self::Tube { r, inner, h } => Mesh::tube(*r, *inner, *h, segments),
            Self::Torus { r, pipe } => Mesh::torus(*r, *pipe, segments),
            Self::Lathe { outline } => Mesh::lathe(outline, segments),
            Self::Extrude { outline, depth } => Mesh::extrude(outline, *depth)?,
            Self::Gear { teeth, r, bore, h } => Mesh::gear(*teeth, *r, *bore, *h),
        })
    }

    /// The same shape `wall` smaller all round, for hollowing. `None` when nothing is left, or
    /// for shapes that are open or have no simple inside.
    fn inset(&self, wall: f32) -> Option<Self> {
        let less = |v: f32, by: f32| (v - by > 1e-3).then_some(v - by);
        let less3 = |v: Vec3, by: f32| (v.min_element() - by > 1e-3).then(|| v - by);
        Some(match self {
            Self::Box { size } => Self::Box { size: less3(*size, wall * 2.0)? },
            Self::Sphere { radii } => Self::Sphere { radii: less3(*radii, wall)? },
            Self::Cylinder { r, h } => Self::Cylinder { r: less(*r, wall)?, h: less(*h, wall * 2.0)? },
            Self::Torus { r, pipe } => Self::Torus { r: *r, pipe: less(*pipe, wall)? },
            _ => return None,
        })
    }
}

/// Copies of a part spread evenly around an axis through the origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ring {
    pub count: usize,
    pub axis: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartSpec {
    pub id: String,
    pub label: String,
    pub note: Option<String>,
    /// `#rrggbb`; a palette colour when absent.
    pub color: Option<String>,
    pub shape: Shape,
    /// Hollow, with walls this thick.
    pub wall: Option<f32>,
    pub at: Vec3,
    pub turn: Quat,
    pub ring: Option<Ring>,
    /// An outer part the cut opens.
    pub shell: bool,
    /// Meant to touch nothing.
    pub floating: bool,
    /// Where it goes when pulled apart; worked out when absent.
    pub explode: Option<Vec3>,
    pub motion: Option<MotionSpec>,
}

impl PartSpec {
    pub fn new(id: &str, shape: Shape) -> Self {
        Self {
            id: id.to_string(),
            label: id.to_string(),
            note: None,
            color: None,
            shape,
            wall: None,
            at: Vec3::ZERO,
            turn: Quat::IDENTITY,
            ring: None,
            shell: false,
            floating: false,
            explode: None,
            motion: None,
        }
    }

    pub fn mesh(&self, segments: usize) -> RenderResult<Mesh> {
        let bad = |why: &str| RenderError::InvalidInput(format!("\"{}\" {why}", self.id));
        let mut mesh = self
            .shape
            .mesh(segments)
            .ok_or_else(|| bad("has an outline that crosses itself. fix: list its corners in order around the edge."))?;
        if let Some(wall) = self.wall {
            let inside = self
                .shape
                .inset(wall)
                .and_then(|s| s.mesh(segments))
                .ok_or_else(|| bad("cannot be hollow with that wall. fix: use a thinner wall on a box, sphere, cylinder or torus."))?;
            mesh = mesh.merged(&inside.inverted());
        }
        mesh = mesh.moved(self.turn, self.at);
        if let Some(ring) = self.ring {
            let count = ring.count.clamp(1, MAX_COPIES);
            let one = mesh.clone();
            for k in 1..count {
                let turn = Quat::from_axis_angle(ring.axis, std::f32::consts::TAU * k as f32 / count as f32);
                mesh = mesh.merged(&one.clone().moved(turn, Vec3::ZERO));
            }
        }
        if mesh.indices.is_empty() || !mesh.positions.iter().all(|p| p.is_finite()) {
            return Err(bad("has no size. fix: give it dimensions above 0."));
        }
        Ok(mesh)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CutawaySpec {
    pub title: Option<String>,
    pub look: Look,
    pub parts: Vec<PartSpec>,
    /// The side the cut takes away, and how far along it the plane rests.
    pub cut: Vec3,
    pub cut_at: f32,
    /// How open the cut starts, 0 to 1.
    pub open: f32,
    /// From the middle of the assembly toward the camera; chosen to face the cut when absent.
    pub view: Option<Vec3>,
    /// Seconds one cycle of motion takes.
    pub cycle: f32,
}

impl Default for CutawaySpec {
    fn default() -> Self {
        Self {
            title: None,
            look: Look::default(),
            parts: Vec::new(),
            cut: Vec3::Z,
            cut_at: 0.0,
            open: CUT_OPEN,
            view: None,
            cycle: 4.0,
        }
    }
}

pub struct Cutaway {
    pub scene: MeshScene3D,
    pub loose: Vec<DisconnectedPart>,
}

/// Told apart by lightness as well as hue, and readable on a light page and a dark one.
const PALETTE: [&str; 8] =
    ["#d9822b", "#4c8fc4", "#5fa777", "#c65d4e", "#d8b13c", "#8a78b8", "#3f9d9a", "#b0785a"];
const SHELL_COLOR: &str = "#a3aeb8";

pub fn compile(spec: &CutawaySpec) -> RenderResult<Cutaway> {
    if spec.parts.is_empty() {
        return Err(RenderError::InvalidInput("the assembly has no parts".into()));
    }
    let parts = &spec.parts[..spec.parts.len().min(MAX_PARTS)];
    let meshes = mesh_within_budget(parts)?;
    let bounds: Vec<Aabb> = meshes.iter().map(Mesh::bounds).collect();
    let whole = bounds.iter().fold(Aabb::EMPTY, |all, b| all.union(*b));
    let radius = whole.radius().max(1e-3);

    let bodies: Vec<Body<'_>> = parts
        .iter()
        .zip(&meshes)
        .map(|(p, mesh)| Body { id: &p.id, mesh, floating: p.floating })
        .collect();
    let loose = disconnected(&bodies, radius * 0.006);

    let normal = spec.cut.normalize_or(Vec3::Z);
    let any_shell = parts.iter().any(|p| p.shell);
    let slice = SliceSpec3D { normal: normal.to_array(), offset: spec.cut_at, open: spec.open.clamp(0.0, 1.0) };
    let view = spec.view.and_then(Vec3::try_normalize).unwrap_or_else(|| default_view(normal));
    let center = whole.center();
    let camera = Camera3D {
        eye: (center + view * fitting(&meshes, center, view)).to_array(),
        target: center.to_array(),
        fov: FOV,
    };

    let lens = Lens {
        tree: Bvh::new(&meshes),
        shells: parts.iter().map(|p| p.shell).collect(),
        bounds: &bounds,
        normal,
        offset: spec.cut_at,
        center,
        radius,
        view,
    };
    let callouts = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let sight = lens.aim(i, &meshes[i]);
            Callout3D {
                part_id: p.id.clone(),
                label: p.label.clone(),
                note: p.note.clone(),
                anchor: sight.anchor.to_array(),
                camera_eye: sight.eye.to_array(),
                camera_target: sight.target.to_array(),
                cutaway: if any_shell { sight.cutaway } else { 0.0 },
            }
        })
        .collect();

    let explode = explode_steps(parts, &bounds, center, radius);
    let quantum = 10f32.powf((radius * 5e-4).log10().ceil());
    let shader = spec.look.compiled()?;
    let mut hue = 0;
    let scene_parts = parts
        .iter()
        .zip(&meshes)
        .zip(explode)
        .map(|((p, mesh), step)| {
            let color = p.color.clone().unwrap_or_else(|| {
                if p.shell {
                    return SHELL_COLOR.to_string();
                }
                hue += 1;
                PALETTE[(hue - 1) % PALETTE.len()].to_string()
            });
            ScenePart3D {
                id: p.id.clone(),
                label: p.label.clone(),
                color,
                positions: flat(&mesh.positions, quantum),
                normals: flat(&mesh.normals, 0.01),
                ao: None,
                indices: mesh.indices.clone(),
                explode_dir: step.to_array().map(|v| snap(v, quantum)),
                cutaway_group: p.shell,
                kinematic: p.motion.as_ref().map(|m| solve(m, spec.cycle)),
            }
        })
        .collect();

    let mut scene = MeshScene3D {
        version: SCENE_VERSION,
        title: spec.title.clone(),
        shader: spec.look.id().to_string(),
        vertex_glsl: shader.vertex_glsl.clone(),
        fragment_glsl: shader.fragment_glsl.clone(),
        parts: scene_parts,
        callouts,
        slice_plane: Some(slice),
        metrics: None,
        camera,
    };
    for v in [&mut scene.camera.eye, &mut scene.camera.target]
        .into_iter()
        .chain(scene.callouts.iter_mut().flat_map(|c| [&mut c.anchor, &mut c.camera_eye, &mut c.camera_target]))
    {
        *v = v.map(|x| snap(x, quantum));
    }
    Ok(Cutaway { scene, loose })
}

/// Meshes as round as the budget allows: small parts need fewer sides than large ones.
fn mesh_within_budget(parts: &[PartSpec]) -> RenderResult<Vec<Mesh>> {
    let rough = parts.iter().map(|p| p.mesh(12)).collect::<RenderResult<Vec<_>>>()?;
    let sizes: Vec<f32> = rough.iter().map(|m| m.bounds().radius()).collect();
    let largest = sizes.iter().copied().fold(1e-6, f32::max);
    let mut sides = 40.0f32;
    loop {
        let meshes = parts
            .iter()
            .zip(&sizes)
            .map(|(p, size)| {
                let share = if p.ring.is_some_and(|r| r.count > 1) { 0.35 } else { match size / largest {
                    // Parts that fit inside one another get the same sides, so their walls run parallel.
                    s if s > 0.6 => 1.0,
                    s if s > 0.3 => 0.7,
                    _ => 0.5,
                } };
                // A multiple of four keeps round parts symmetric about the cut.
                p.mesh((((sides * share / 4.0).round() as usize) * 4).max(8))
            })
            .collect::<RenderResult<Vec<_>>>()?;
        let total: usize = meshes.iter().map(|m| m.positions.len()).sum();
        if total <= MAX_VERTICES {
            return Ok(meshes);
        }
        if sides <= 8.0 {
            return Err(RenderError::InvalidInput(format!(
                "the assembly is too detailed ({total} corners, limit {MAX_VERTICES}). fix: use fewer copies or gear teeth."
            )));
        }
        sides *= 0.7;
    }
}

fn snap(v: f32, quantum: f32) -> f32 {
    let steps = (v / quantum).round();
    // Dividing by a whole number prints as a short decimal where multiplying by 0.001 does not.
    let v = if quantum < 1.0 { steps / (1.0 / quantum).round() } else { steps * quantum };
    if v == 0.0 { 0.0 } else { v }
}

fn flat(points: &[Vec3], quantum: f32) -> Vec<f32> {
    points.iter().flat_map(|p| p.to_array()).map(|v| snap(v, quantum)).collect()
}

/// How far along `view` a camera must stand to hold every point, with a little room.
fn fitting(meshes: &[Mesh], center: Vec3, view: Vec3) -> f32 {
    let right = Vec3::Y.cross(view).normalize_or(Vec3::X);
    let up = view.cross(right);
    let half = (FOV.to_radians() * 0.5).tan() * 0.88;
    let needs = |p: &Vec3| {
        let d = *p - center;
        d.dot(view) + d.dot(right).abs().max(d.dot(up).abs()) / half
    };
    meshes.iter().flat_map(|m| &m.positions).map(needs).fold(0.0, f32::max)
}

/// Three quarters on, from the side the cut opens.
fn default_view(normal: Vec3) -> Vec3 {
    let side = if normal.y.abs() > 0.8 { Vec3::Z } else { normal.cross(Vec3::Y).normalize() * -1.0 };
    (normal + side * 0.6 + Vec3::Y * 0.5).normalize()
}

/// Where each part goes when the assembly is pulled apart: outward from the middle. Parts that
/// share a middle would stay inside each other, so those are stacked upward, smallest first.
fn explode_steps(parts: &[PartSpec], bounds: &[Aabb], center: Vec3, radius: f32) -> Vec<Vec3> {
    let mut steps: Vec<Vec3> = bounds.iter().map(|b| (b.center() - center) * 1.1).collect();
    let mut nested: Vec<usize> =
        (0..parts.len()).filter(|i| steps[*i].length() < radius * 0.2 && parts[*i].explode.is_none()).collect();
    nested.sort_by(|a, b| bounds[*a].radius().total_cmp(&bounds[*b].radius()));
    let mut top: Option<f32> = None;
    for i in nested {
        let (low, high) = (bounds[i].min.y, bounds[i].max.y);
        let lift = top.map_or(0.0, |t| t + radius * 0.12 - low);
        steps[i] = Vec3::Y * lift;
        top = Some(high + lift);
    }
    // Parts that turn or slide together come apart together only if asked to.
    steps.iter_mut().zip(parts).for_each(|(s, p)| *s = p.explode.unwrap_or(*s));
    steps
}

/// Finds, for each part, a place to stand from which nothing hides it.
struct Lens<'a> {
    tree: Bvh,
    shells: Vec<bool>,
    bounds: &'a [Aabb],
    normal: Vec3,
    offset: f32,
    center: Vec3,
    radius: f32,
    view: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct Sight {
    eye: Vec3,
    target: Vec3,
    anchor: Vec3,
    cutaway: f32,
    /// Share of the part's near side in plain sight.
    clear: f32,
}

const DIRECTIONS: usize = 56;
const SAMPLES: usize = 14;
const CLEAR_ENOUGH: f32 = 0.6;

impl Lens<'_> {
    /// The best view with the assembly closed; failing that with the shells cut, then without them.
    fn aim(&self, part: usize, mesh: &Mesh) -> Sight {
        let mut best: Option<Sight> = None;
        for cutaway in [0.0, CUT_OPEN, 1.0] {
            // A shell cannot be shown by taking it away.
            if self.shells[part] && cutaway >= 1.0 {
                break;
            }
            let sight = self.look_around(part, mesh, cutaway);
            if best.is_none_or(|b| sight.clear > b.clear + 0.1) {
                best = Some(sight);
            }
            if sight.clear >= CLEAR_ENOUGH {
                break;
            }
        }
        best.expect("the closed view was tried")
    }

    fn look_around(&self, part: usize, mesh: &Mesh, cutaway: f32) -> Sight {
        let own = &self.bounds[part];
        let target = own.center();
        // Points spread over the surface, each with the way it faces. A shell loses what is cut.
        let every = (mesh.indices.len() / 3 / SAMPLES).max(1);
        let mut points: Vec<(Vec3, Vec3)> = mesh
            .triangles()
            .step_by(every)
            .map(|t| (centroid(&t), (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero()))
            .collect();
        if self.shells[part] && cutaway > 0.0 {
            points.retain(|(p, _)| self.normal.dot(*p) <= self.offset);
        }
        let fit = own.radius() * 1.7 / (FOV.to_radians() * 0.5).sin();
        let mut best = Sight {
            eye: target + self.view * fit.max(self.radius * 2.5),
            target,
            anchor: target,
            cutaway,
            clear: 0.0,
        };
        let mut best_score = f32::NEG_INFINITY;
        for i in 0..=DIRECTIONS {
            let dir = if i == 0 { self.view } else { spread(i - 1, DIRECTIONS) };
            // Close enough to fill the frame, but never from inside another part.
            let near = target + dir * fit.max(self.radius * 0.55);
            let inside = (0..self.bounds.len()).any(|j| {
                j != part
                    && !(self.shells[j] && self.is_gone(near, cutaway))
                    && self.bounds[j].contains(near, self.radius * 0.05)
            });
            let eye = if inside { self.outside(target, dir) } else { near };
            let (mut facing, mut seen, mut anchor) = (0, 0, None::<(f32, Vec3)>);
            for (p, n) in &points {
                let toward = (eye - *p).normalize_or_zero();
                let turned = n.dot(toward);
                // The far side, or the inside of a hollow part, is not what a view should show.
                if turned < 0.1 || self.hidden(eye, *p, cutaway, |other| other == part) {
                    continue;
                }
                facing += 1;
                if !self.hidden(eye, *p, cutaway, |other| other != part) {
                    seen += 1;
                    if anchor.is_none_or(|(t, _)| turned > t) {
                        anchor = Some((turned, *p));
                    }
                }
            }
            let Some((_, anchor)) = anchor else { continue };
            let clear = seen as f32 / facing as f32;
            // Of clear views, the one nearest to where the learner already stands; not from
            // below, nor from straight above.
            let score = clear + 0.18 * dir.dot(self.view) - 0.25 * (-dir.y).max(0.0) - 0.2 * (dir.y - 0.8).max(0.0);
            if score > best_score {
                best_score = score;
                best = Sight { eye, target, anchor, cutaway, clear };
            }
        }
        best
    }

    /// Along `dir` from `from`, just past the whole assembly.
    fn outside(&self, from: Vec3, dir: Vec3) -> Vec3 {
        let to_center = self.center - from;
        let along = to_center.dot(dir);
        let past = self.radius * 1.15;
        let half = (past * past - (to_center.length_squared() - along * along)).max(0.0).sqrt();
        from + dir * (along + half)
    }

    /// Whether a shell is missing at `p` when the cut is this open.
    fn is_gone(&self, p: Vec3, cutaway: f32) -> bool {
        cutaway >= 1.0 || (cutaway > 0.0 && self.normal.dot(p) > self.offset)
    }

    /// Whether any of `these` parts stands between.
    fn hidden(&self, eye: Vec3, p: Vec3, cutaway: f32, these: impl Fn(usize) -> bool) -> bool {
        let ray = p - eye;
        self.tree.blocked(eye, p, |hit: &Hit| {
            these(hit.part) && !(self.shells[hit.part] && self.is_gone(eye + ray * hit.t, cutaway))
        })
    }
}

/// Evenly spread directions (a Fibonacci sphere).
fn spread(i: usize, of: usize) -> Vec3 {
    let y = 1.0 - (i as f32 + 0.5) * 2.0 / of as f32;
    let r = (1.0 - y * y).sqrt();
    let (sin, cos) = (i as f32 * 2.399_963_1).sin_cos();
    Vec3::new(r * cos, y, r * sin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom3d::kinematics::Motion;

    fn part(id: &str, shape: Shape, at: (f32, f32, f32)) -> PartSpec {
        PartSpec { at: at.into(), ..PartSpec::new(id, shape) }
    }

    fn motor() -> CutawaySpec {
        let shell = PartSpec {
            shell: true,
            wall: Some(0.1),
            ..part("case", Shape::Cylinder { r: 1.0, h: 2.0 }, (0.0, 0.0, 0.0))
        };
        let rotor = PartSpec {
            motion: Some(MotionSpec { motion: Motion::Turn { pivot: Vec3::ZERO, axis: Vec3::Y, turns: 1.0 }, lag: 0.0 }),
            ..part("rotor", Shape::Cylinder { r: 0.5, h: 1.2 }, (0.0, 0.0, 0.0))
        };
        let shaft = part("shaft", Shape::Cylinder { r: 0.12, h: 3.0 }, (0.0, 0.3, 0.0));
        CutawaySpec { parts: vec![shell, rotor, shaft], ..Default::default() }
    }

    /// Recomputes a callout's line of sight from the published scene alone.
    fn sees(scene: &MeshScene3D, id: &str) -> bool {
        let c = scene.callouts.iter().find(|c| c.part_id == id).expect(id);
        let slice = scene.slice_plane.expect("a cut");
        let meshes: Vec<Mesh> = scene
            .parts
            .iter()
            .map(|p| Mesh {
                positions: p.positions.as_chunks::<3>().0.iter().map(|p| Vec3::from(*p)).collect(),
                normals: p.normals.as_chunks::<3>().0.iter().map(|p| Vec3::from(*p)).collect(),
                indices: p.indices.clone(),
            })
            .collect();
        let (eye, anchor) = (Vec3::from(c.camera_eye), Vec3::from(c.anchor));
        // Stops just short of the anchor, which is on the surface.
        let to = eye + (anchor - eye) * 0.98;
        !Bvh::new(&meshes).blocked(eye, to, |hit| {
            let p = eye + (to - eye) * hit.t;
            let gone = c.cutaway >= 1.0 || (c.cutaway > 0.0 && Vec3::from(slice.normal).dot(p) > slice.offset);
            !(scene.parts[hit.part].cutaway_group && gone)
        })
    }

    #[test]
    fn a_part_inside_a_closed_case_gets_a_view_through_the_cut() {
        let made = compile(&motor()).unwrap();
        assert_eq!(made.loose, []);
        let scene = &made.scene;
        let view = |id: &str| scene.callouts.iter().find(|c| c.part_id == id).unwrap();
        for p in &scene.parts {
            assert!(sees(scene, &p.id), "{} is hidden from its own view: {:?}", p.id, view(&p.id));
        }
        assert_eq!(view("case").cutaway, 0.0, "the outside needs no cut");
        assert_eq!(view("rotor").cutaway, CUT_OPEN, "the inside does");
        assert!(view("rotor").camera_eye[2] > 0.0, "and is seen from the open side");
        // Closed, the same line of sight is blocked: the check above can fail.
        let mut shut = scene.clone();
        shut.callouts.iter_mut().for_each(|c| c.cutaway = 0.0);
        assert!(!sees(&shut, "rotor"));
    }

    #[test]
    fn a_part_hidden_from_the_front_is_seen_from_where_it_is_open() {
        // Walls on the camera's side, above and to the left.
        let wall = |id: &str, size: (f32, f32, f32), at| part(id, Shape::Box { size: size.into() }, at);
        let spec = CutawaySpec {
            parts: vec![
                wall("floor", (3.0, 0.2, 3.0), (0.0, -0.6, 0.0)),
                wall("front", (3.0, 2.0, 0.2), (0.0, 0.3, 1.0)),
                wall("side", (0.2, 2.0, 2.2), (1.4, 0.3, 0.0)),
                part("lamp", Shape::Sphere { radii: Vec3::splat(0.4) }, (0.3, -0.15, 0.0)),
            ],
            ..Default::default()
        };
        let made = compile(&spec).unwrap();
        assert!(sees(&made.scene, "lamp"));
        let mut from_the_front = made.scene.clone();
        from_the_front.callouts[3].camera_eye = made.scene.camera.eye;
        assert!(!sees(&from_the_front, "lamp"), "the opening view does not show it");
    }

    #[test]
    fn a_scene_is_repeatable_small_and_says_what_is_wrong() {
        let (a, b) = (compile(&motor()).unwrap(), compile(&motor()).unwrap());
        assert_eq!(a.scene, b.scene);
        assert_eq!(a.scene.parts[1].kinematic.as_ref().unwrap().period, 4.0);
        assert!(a.scene.parts.iter().all(|p| p.positions.len() == p.normals.len() && !p.vertex_free()));
        // Nested parts come out one above the other.
        let lift = |i: usize| a.scene.parts[i].explode_dir[1];
        assert!(lift(1) == 0.0 && lift(0) > lift(2) && lift(2) > 1.0, "{} {} {}", lift(0), lift(1), lift(2));

        let bolts = PartSpec { ring: Some(Ring { count: 48, axis: Vec3::Y }), ..part("bolts", Shape::Gear { teeth: 60, r: 0.2, bore: 0.05, h: 0.1 }, (1.0, 0.0, 0.0)) };
        let heavy = compile(&CutawaySpec { parts: vec![bolts], ..Default::default() }).err().unwrap().to_string();
        assert!(heavy.contains("fix:"), "{heavy}");
        let solid = PartSpec { wall: Some(3.0), ..part("lid", Shape::Box { size: Vec3::ONE }, (0.0, 0.0, 0.0)) };
        let thick = compile(&CutawaySpec { parts: vec![solid], ..Default::default() }).err().unwrap().to_string();
        assert!(thick.contains("\"lid\"") && thick.contains("fix:"), "{thick}");
    }

    impl ScenePart3D {
        fn vertex_free(&self) -> bool {
            self.positions.is_empty() || self.indices.iter().any(|i| *i as usize * 3 >= self.positions.len())
        }
    }
}
