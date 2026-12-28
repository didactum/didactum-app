//! Compiles a described solid into a 3D scene: built from simple shapes with hard edges or melted
//! together like clay, cut open on a plane, and measured.
//!
//! The scene is the JSON the Stage's 3D view draws for every form (`MeshScene3D`, version 1).
//! A cut solid is three parts: what is left, its solid cut face, and the piece that came off. Only
//! the last is in the `cutaway_group`, so opening the cut sweeps that piece away and leaves the
//! real cut face standing, and pulling the scene apart lifts it off like a lid.

use crate::csg::{self, measure_mesh, Mesh, MeshMeasure, PreparedPlaneSlicer, SlicedSolid};
use crate::sdf::{self, ambient_occlusion, Blend, Field, Primitive};
use crate::{RenderError, RenderResult};
use glam::{DAffine3, DVec3};
use serde::Serialize;
use std::collections::HashMap;

/// The most shapes in one scene.
pub const MAX_SHAPES: usize = 24;
/// What one scene may weigh: about 300 KB of JSON.
pub const MAX_VERTICES: usize = 8_000;
/// Sides of a round solid.
const SEGMENTS: usize = 48;
const FOV: f64 = 32.0;
/// Where the learner first stands: in front, a little to the right and above.
const VIEW: DVec3 = DVec3::new(0.52, 0.42, 0.74);
/// Faces meeting at less than about 40 degrees are one smooth surface.
const SMOOTH: f64 = 0.76;
/// Of one lightness, which stands out from the page by 3 to 1 in both themes once shaded.
const PALETTE: [&str; 6] = ["#6bb0e6", "#e58b7d", "#6fbf8a", "#ab9bd6", "#4fbdb9", "#d99b70"];
const CUT_FACE: &str = "#f2bf55";
const CUT_FACE_ON_GOLD: &str = "#6bb0e6";

/// A solid as described: a shape, or shapes combined.
#[derive(Debug, Clone, PartialEq)]
pub enum Solid {
    Shape {
        shape: Primitive,
        place: DAffine3,
        /// Modelled in clay even where a sharp mesh would do.
        clay: bool,
    },
    /// The first part with each of the rest in turn. `melt` is how far the seams run together.
    Combined { how: Blend, melt: f64, parts: Vec<Solid> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub id: String,
    pub label: String,
    /// `#rrggbb`; a palette colour when absent.
    pub color: Option<String>,
    pub solid: Solid,
}

/// Keeps the side where `normal . p <= offset`.
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    pub normal: DVec3,
    pub offset: f64,
    /// Names the cut face, which then can be visited.
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    TactileClay,
    TechnicalCutaway,
}

impl Finish {
    pub fn id(self) -> &'static str {
        match self {
            Self::TactileClay => "tactile-clay",
            Self::TechnicalCutaway => "technical-cutaway",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SculptSpec {
    pub pieces: Vec<Piece>,
    pub cut: Option<Cut>,
    /// Clay for clay and technical for sharp solids when absent.
    pub finish: Option<Finish>,
    /// The unit of length, e.g. `cm`.
    pub units: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sculpture {
    pub scene: SculptScene,
    /// Set when the cut touches nothing: how far the solids reach along it.
    pub cut_missed: Option<(f64, f64)>,
    /// How far around a point its shade is gathered from.
    reach: f64,
}

/// Numbers are rounded for the wire and kept as `f64`, so they print as short as they are.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SculptScene {
    pub version: u32,
    pub shader: &'static str,
    /// Empty until a look is compiled in; the view then draws the scene flat-shaded.
    pub vertex_glsl: String,
    pub fragment_glsl: String,
    pub parts: Vec<ScenePart>,
    pub callouts: Vec<SceneCallout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice_plane: Option<ScenePlane>,
    pub metrics: SceneMetrics,
    pub camera: SceneCamera,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScenePart {
    pub id: String,
    pub label: String,
    pub color: String,
    pub positions: Vec<f64>,
    pub normals: Vec<f64>,
    pub ao: Vec<f64>,
    pub indices: Vec<u32>,
    pub explode_dir: [f64; 3],
    pub cutaway_group: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneCallout {
    pub part_id: String,
    pub label: String,
    pub anchor: [f64; 3],
    pub camera_eye: [f64; 3],
    pub camera_target: [f64; 3],
    /// How far the cut must be open for this view.
    pub cutaway: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScenePlane {
    pub normal: [f64; 3],
    pub offset: f64,
    pub open: f64,
}

/// Of what is left after the cut. Pieces are measured one by one and added up.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneMetrics {
    pub volume: f64,
    /// Including the cut face.
    pub surface_area: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_area: Option<f64>,
    pub units: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneCamera {
    pub eye: [f64; 3],
    pub target: [f64; 3],
    pub fov: f64,
}

impl Solid {
    fn shapes(&self) -> usize {
        match self {
            Self::Shape { .. } => 1,
            Self::Combined { parts, .. } => parts.iter().map(Self::shapes).sum(),
        }
    }

    /// Whether only a distance field can hold it: melted seams, or a shape with no flat-sided form.
    pub fn is_clay(&self) -> bool {
        match self {
            Self::Shape { shape, clay, .. } => *clay || sharp_mesh(shape, 8).is_none(),
            Self::Combined { melt, parts, .. } => *melt > 0.0 || parts.iter().any(Self::is_clay),
        }
    }

    fn is_round(&self) -> bool {
        match self {
            Self::Shape { shape, .. } => {
                !matches!(shape, Primitive::RoundedBox { .. } | Primitive::Prism { .. })
            }
            Self::Combined { parts, .. } => parts.iter().any(Self::is_round),
        }
    }

    pub fn field(&self) -> Field {
        match self {
            Self::Shape { shape, place, .. } => Field::shape(*shape, place),
            Self::Combined { how, melt, parts } => {
                Field::Blend { how: *how, k: *melt, parts: parts.iter().map(Self::field).collect() }
            }
        }
    }

    /// The solid with sharp edges, its round shapes given `segments` sides.
    pub fn mesh(&self, segments: usize) -> RenderResult<Mesh> {
        match self {
            Self::Shape { shape, place, .. } => sharp_mesh(shape, segments)
                .map(|m| m.placed(place))
                .ok_or_else(|| RenderError::InvalidInput("This shape is only made in clay.".into())),
            Self::Combined { how, parts, .. } => {
                let op = match how {
                    Blend::Union => csg::BoolOp::Union,
                    Blend::Subtract => csg::BoolOp::Difference,
                    Blend::Intersect => csg::BoolOp::Intersection,
                };
                let mut each = parts.iter().map(|p| p.mesh(segments));
                let first = each.next().unwrap_or_else(|| Ok(Mesh::default()))?;
                each.try_fold(first, |solid, next| csg::boolean(&solid, &next?, op).map_err(plainly))
            }
        }
    }
}

fn sharp_mesh(shape: &Primitive, segments: usize) -> Option<Mesh> {
    Some(match *shape {
        Primitive::RoundedBox { size, round } if round <= 0.0 => Mesh::cuboid(size),
        Primitive::Sphere { radius } => Mesh::sphere(radius, segments),
        Primitive::Cylinder { radius, height } => Mesh::cylinder(radius, height, segments),
        Primitive::Cone { bottom, top, height } => Mesh::cone(bottom, top, height, segments),
        Primitive::Prism { sides, radius, height } => Mesh::prism(sides as usize, radius, height),
        _ => return None,
    })
}

fn plainly(e: csg::CsgError) -> RenderError {
    RenderError::InvalidInput(match e {
        csg::CsgError::Unresolved => {
            "Two of these surfaces almost coincide and cannot be told apart. fix: overlap them clearly, or move one a little.".into()
        }
        csg::CsgError::TooDetailed(_) => "This solid has too many faces. fix: combine fewer round shapes.".into(),
        csg::CsgError::NoDirection => "The slice needs a direction. fix: normal:(0,1,0).".into(),
        other => format!("This solid cannot be built: {other}. fix: use sizes above 0."),
    })
}

/// A piece in full detail, whole or cut.
struct Modelled {
    kept: SlicedSolid,
    /// The other side of the cut.
    off: Option<SlicedSolid>,
    /// Slopes for clay, whose shading should not show its grid.
    clay: Option<(Field, f64)>,
    size: MeshMeasure,
    cap_area: f64,
}

pub fn compile(spec: &SculptSpec) -> RenderResult<Sculpture> {
    let bad = |why: &str| RenderError::InvalidInput(why.to_string());
    if spec.pieces.is_empty() {
        return Err(bad("There is no solid yet. fix: start with one, like box block size:2,1,1."));
    }
    if spec.pieces.iter().map(|p| p.solid.shapes()).sum::<usize>() > MAX_SHAPES {
        return Err(RenderError::InvalidInput(format!("A sculpt holds {MAX_SHAPES} shapes. fix: use fewer.")));
    }
    // As round as fits: what a surface weighs goes with the square of its detail.
    let mut detail = 1.0;
    let mut sizes = Vec::new();
    while detail > 0.2 {
        let models = spec.pieces.iter().map(|p| model(p, spec.cut.as_ref(), detail)).collect::<RenderResult<Vec<_>>>()?;
        let solids = || models.iter().flat_map(|m| [Some(&m.kept.solid), m.off.as_ref().map(|o| &o.solid)]).flatten();
        if solids().all(Mesh::is_empty) {
            return Err(bad("Nothing is left of this solid. fix: subtract something smaller, or make the shapes overlap."));
        }
        // Measured once, at full detail: a crowded scene looks plainer and still reads true.
        if sizes.is_empty() {
            sizes = models.iter().map(|m| (m.size, m.cap_area)).collect();
        }
        let mut weight = solids().map(|m| m.positions.len()).sum::<usize>();
        if weight <= MAX_VERTICES {
            let made = assemble(spec, &models, &sizes);
            weight = made.scene.parts.iter().map(|p| p.positions.len() / 3).sum();
            if weight <= MAX_VERTICES {
                return Ok(shaded(spec, made));
            }
        }
        detail *= (MAX_VERTICES as f64 / weight as f64).sqrt().min(0.9) * 0.95;
    }
    Err(bad("This sculpt is too detailed to draw smoothly. fix: use fewer round shapes."))
}

fn model(piece: &Piece, cut: Option<&Cut>, detail: f64) -> RenderResult<Modelled> {
    let scaled = |n: usize| (n as f64 * detail / 4.0).round() as usize * 4;
    // Halving the detail of a curved solid quadruples what its flat faces miss, so two sizes give the
    // one they are heading for: the smooth solid the learner was told about, not its facets.
    let mut coarse = None;
    let (mesh, clay) = if piece.solid.is_clay() {
        let field = piece.solid.field();
        match sdf::extract(&field, scaled(sdf::DEFAULT_RESOLUTION)) {
            Ok(clay) => {
                if detail >= 1.0 {
                    coarse = sdf::extract(&field, sdf::DEFAULT_RESOLUTION / 2).ok().map(|c| c.mesh);
                }
                (clay.mesh, Some((field, clay.cell)))
            }
            Err(sdf::SdfError::Empty) => (Mesh::default(), None),
            Err(e) => return Err(RenderError::InvalidInput(format!("This clay cannot be modelled: {e}. fix: use sizes above 0."))),
        }
    } else {
        if detail >= 1.0 && piece.solid.is_round() {
            coarse = piece.solid.mesh(SEGMENTS / 2).ok();
        }
        (piece.solid.mesh(scaled(SEGMENTS))?, None)
    };
    let smooth = |fine: f64, coarse: Option<f64>| match coarse {
        Some(c) if (fine - c).abs() < 0.1 * fine.abs() => (4.0 * fine - c) / 3.0,
        _ => fine,
    };

    let Some(cut) = cut else {
        let (fine, half) = (measure_mesh(&mesh), coarse.as_ref().map(measure_mesh));
        let size = MeshMeasure {
            volume: smooth(fine.volume, half.map(|h| h.volume)),
            surface_area: smooth(fine.surface_area, half.map(|h| h.surface_area)),
        };
        let kept = SlicedSolid { cap_start: mesh.triangles.len(), solid: mesh, cap_area: 0.0 };
        return Ok(Modelled { kept, off: None, clay, size, cap_area: 0.0 });
    };
    let slice = |m: &Mesh, normal: DVec3, offset: f64| {
        PreparedPlaneSlicer::new(m, normal).and_then(|knife| knife.slice(offset)).map_err(plainly)
    };
    let normal = cut.normal.try_normalize().ok_or_else(|| plainly(csg::CsgError::NoDirection))?;
    let kept = slice(&mesh, normal, cut.offset)?;
    let off = slice(&mesh, -normal, -cut.offset)?;
    let half = coarse.and_then(|m| slice(&m, normal, cut.offset).ok());
    let (fine, rough) = (measure_mesh(&kept.solid), half.as_ref().map(|h| measure_mesh(&h.solid)));
    Ok(Modelled {
        size: MeshMeasure {
            volume: smooth(fine.volume, rough.map(|r| r.volume)),
            surface_area: smooth(fine.surface_area, rough.map(|r| r.surface_area)),
        },
        cap_area: smooth(kept.cap_area, half.map(|h| h.cap_area)),
        off: Some(off).filter(|o| !o.solid.is_empty()),
        kept,
        clay,
    })
}

fn assemble(spec: &SculptSpec, models: &[Modelled], sizes: &[(MeshMeasure, f64)]) -> Sculpture {
    let (low, high) = models
        .iter()
        .flat_map(|m| [Some(&m.kept.solid), m.off.as_ref().map(|o| &o.solid)])
        .flatten()
        .filter(|m| !m.is_empty())
        .map(Mesh::bounds)
        .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        .unwrap_or_default();
    let (center, radius) = ((low + high) / 2.0, ((high - low).length() / 2.0).max(1e-6));
    let round = Rounding::to(radius);

    let cut = spec.cut.as_ref().map(|c| (c.normal.normalize_or(DVec3::Y), c));
    let capped = models.iter().any(|m| m.kept.cap_start < m.kept.solid.triangles.len());
    let mut scene = SculptScene {
        version: 1,
        shader: "",
        vertex_glsl: String::new(),
        fragment_glsl: String::new(),
        parts: Vec::new(),
        callouts: Vec::new(),
        slice_plane: None,
        metrics: SceneMetrics { volume: 0.0, surface_area: 0.0, cap_area: None, units: spec.units.clone() },
        camera: SceneCamera { eye: [0.0; 3], target: round.point(center), fov: FOV },
    };
    let clay = models.iter().any(|m| m.clay.is_some());
    scene.shader = spec.finish.unwrap_or(if clay { Finish::TactileClay } else { Finish::TechnicalCutaway }).id();

    let away = radius * 1.12 / (FOV.to_radians() / 2.0).sin();
    let view = match cut.filter(|_| capped) {
        // Stand where the cut face can be seen.
        Some((normal, _)) => {
            let aside = VIEW - normal * VIEW.dot(normal);
            (normal + aside.normalize_or(normal.any_orthonormal_vector()) * 0.8).normalize()
        }
        None => VIEW.normalize(),
    };
    scene.camera.eye = round.point(center + view * away);

    for (n, (piece, m)) in spec.pieces.iter().zip(models).enumerate() {
        let color = piece.color.clone().unwrap_or_else(|| PALETTE[n % PALETTE.len()].to_string());
        let part = |id: String, label: &str, color: &str, skin: Skin, explode: DVec3, off: bool| ScenePart {
            id,
            label: label.to_string(),
            color: color.to_string(),
            positions: skin.positions.iter().flat_map(|p| round.point(*p)).collect(),
            normals: skin.normals.iter().flat_map(|n| n.to_array().map(hundredths)).collect(),
            ao: Vec::new(),
            indices: skin.indices,
            explode_dir: round.point(explode),
            cutaway_group: off,
        };
        let (body, cap) = m.kept.solid.triangles.split_at(m.kept.cap_start);
        if !body.is_empty() {
            let skin = Skin::of(&m.kept.solid.positions, body, m.clay.as_ref());
            scene.parts.push(part(piece.id.clone(), &piece.label, &color, skin, DVec3::ZERO, false));
        }
        let Some((normal, cut)) = cut else { continue };
        if !cap.is_empty() {
            let skin = Skin::flat(&m.kept.solid.positions, cap, normal);
            let shown = if gold(&color) { CUT_FACE_ON_GOLD } else { CUT_FACE };
            let label = cut.label.as_deref().unwrap_or(&piece.label);
            scene.parts.push(part(format!("{}-cut", piece.id), label, shown, skin, DVec3::ZERO, false));
        }
        if let Some(off) = &m.off {
            let (body, cap) = off.solid.triangles.split_at(off.cap_start);
            let mut skin = Skin::of(&off.solid.positions, body, m.clay.as_ref());
            skin.add(Skin::flat(&off.solid.positions, cap, -normal));
            let lift = normal * (high - low).dot(normal.abs()) * 0.5;
            scene.parts.push(part(format!("{}-off", piece.id), &piece.label, &color, skin, lift, true));
        }
    }

    scene.metrics.volume = sizes.iter().map(|(size, _)| size.volume).sum();
    scene.metrics.surface_area = sizes.iter().map(|(size, _)| size.surface_area).sum();
    let mut cut_missed = None;
    if let Some((normal, c)) = cut {
        scene.metrics.cap_area = Some(sizes.iter().map(|(_, cap)| cap).sum());
        if scene.parts.iter().any(|p| p.cutaway_group) {
            // A hair below the cut, so none of the piece that came off is left lying on it.
            let offset = round.length(c.offset - radius * 2e-3);
            scene.slice_plane = Some(ScenePlane { normal: normal.to_array().map(precise), offset, open: 1.0 });
        }
        if !capped {
            let ends = models.iter().flat_map(|m| [Some(&m.kept.solid), m.off.as_ref().map(|o| &o.solid)]).flatten();
            let along = ends.flat_map(|m| m.positions.iter().map(|p| normal.dot(*p)));
            cut_missed = along.fold(None, |ends: Option<(f64, f64)>, h| {
                Some(ends.map_or((h, h), |(lo, hi)| (lo.min(h), hi.max(h))))
            });
        }
    }

    // Anything the author named can be visited.
    let named = |part: &ScenePart| match part.id.strip_suffix("-cut") {
        Some(_) => spec.cut.as_ref().is_some_and(|c| c.label.is_some()),
        None => !part.cutaway_group && spec.pieces.iter().any(|p| p.id == part.id && p.label != p.id),
    };
    for part in scene.parts.iter().filter(|p| named(p)) {
        let points: Vec<DVec3> = part.positions.as_chunks::<3>().0.iter().map(|p| DVec3::from_array(*p)).collect();
        let (lo, hi) = points.iter().fold((points[0], points[0]), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
        let (target, size) = ((lo + hi) / 2.0, ((hi - lo).length() / 2.0).max(radius * 0.25));
        let anchor = points.iter().copied().max_by(|a, b| (*a - target).dot(view).total_cmp(&(*b - target).dot(view)));
        scene.callouts.push(SceneCallout {
            part_id: part.id.clone(),
            label: part.label.clone(),
            anchor: round.point(anchor.unwrap_or(target)),
            camera_eye: round.point(target + view * size * 1.3 / (FOV.to_radians() / 2.0).sin()),
            camera_target: round.point(target),
            cutaway: if scene.slice_plane.is_some() { 1.0 } else { 0.0 },
        });
    }
    Sculpture { scene, cut_missed, reach: radius * 0.35 }
}

/// Darkens the creases. Last, and once, since it costs more than all the rest.
fn shaded(spec: &SculptSpec, mut made: Sculpture) -> Sculpture {
    let whole = Field::Blend { how: Blend::Union, k: 0.0, parts: spec.pieces.iter().map(|p| p.solid.field()).collect() };
    let left = spec.cut.as_ref().map(|cut| Field::Blend {
        how: Blend::Intersect,
        k: 0.0,
        parts: vec![whole.clone(), Field::Below { normal: cut.normal.normalize_or(DVec3::Y), offset: cut.offset }],
    });
    for part in &mut made.scene.parts {
        // The piece that came off is shaded as it was in place, so the closed solid looks whole.
        let field = left.as_ref().filter(|_| !part.cutaway_group).unwrap_or(&whole);
        let points = part.positions.as_chunks::<3>().0.iter().zip(part.normals.as_chunks::<3>().0);
        part.ao = points
            .map(|(p, n)| hundredths(ambient_occlusion(field, DVec3::from_array(*p), DVec3::from_array(*n), made.reach)))
            .collect();
    }
    made
}

/// Positions to about a twenty-thousandth of the scene. Corners that were one point stay one point.
struct Rounding(f64);

impl Rounding {
    fn to(radius: f64) -> Self {
        Self(10f64.powi(-(radius * 5e-5).log10().ceil() as i32))
    }

    fn length(&self, v: f64) -> f64 {
        (v * self.0).round() / self.0 + 0.0
    }

    fn point(&self, p: DVec3) -> [f64; 3] {
        p.to_array().map(|v| self.length(v))
    }
}

fn hundredths(v: f64) -> f64 {
    (v * 100.0).round() / 100.0 + 0.0
}

fn precise(v: f64) -> f64 {
    (v * 1e6).round() / 1e6 + 0.0
}

/// Whether a colour is too near the cut face's own to show it.
fn gold(hex: &str) -> bool {
    let of = |h: &str| u32::from_str_radix(h.trim_start_matches('#'), 16).unwrap_or(0);
    let (a, b) = (of(hex), of(CUT_FACE));
    let far = |shift: u32| ((a >> shift & 255) as i32 - (b >> shift & 255) as i32).abs();
    far(16) + far(8) + far(0) < 110
}

/// A surface ready to shade: one vertex for each corner and direction it faces.
#[derive(Default)]
struct Skin {
    positions: Vec<DVec3>,
    normals: Vec<DVec3>,
    indices: Vec<u32>,
}

impl Skin {
    fn add(&mut self, other: Self) {
        let base = self.positions.len() as u32;
        self.positions.extend(other.positions);
        self.normals.extend(other.normals);
        self.indices.extend(other.indices.iter().map(|i| i + base));
    }

    fn flat(at: &[DVec3], triangles: &[[u32; 3]], normal: DVec3) -> Self {
        Self::with(at, triangles, |_, _| normal)
    }

    fn of(at: &[DVec3], triangles: &[[u32; 3]], clay: Option<&(Field, f64)>) -> Self {
        let mut around: HashMap<u32, Vec<(DVec3, f64)>> = HashMap::new();
        let faces: Vec<(DVec3, f64, bool)> = triangles
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|i| at[i as usize]);
                let cross = (b - a).cross(c - a);
                let longest = (b - a).length_squared().max((c - b).length_squared()).max((a - c).length_squared());
                // A needle has no direction worth trusting.
                (cross.normalize_or_zero(), cross.length(), cross.length() > 1e-5 * longest)
            })
            .collect();
        for (t, (n, area, _)) in triangles.iter().zip(&faces) {
            for i in t {
                around.entry(*i).or_default().push((*n, *area));
            }
        }
        Self::with(at, triangles, |face, i| {
            let near = &around[&i];
            let (own, _, sound) = faces[face];
            let largest = || near.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map_or(DVec3::Y, |(n, _)| *n);
            let own = if sound { own } else { largest() };
            let faceted: DVec3 = near.iter().filter(|(n, _)| n.dot(own) > SMOOTH).map(|(n, area)| *n * *area).sum();
            let faceted = faceted.normalize_or(own);
            match clay {
                Some((field, cell)) => {
                    let slope = field.normal(at[i as usize], cell * 0.05);
                    // On a sharp crease the slope can be undefined; the faces around it are not.
                    if slope.dot(faceted) > 0.3 { slope } else { faceted }
                }
                None => faceted,
            }
        })
    }

    fn with(at: &[DVec3], triangles: &[[u32; 3]], normal: impl Fn(usize, u32) -> DVec3) -> Self {
        let mut skin = Self::default();
        let mut known: HashMap<(u32, [i32; 3]), u32> = HashMap::new();
        for (face, t) in triangles.iter().enumerate() {
            for i in t {
                let n = normal(face, *i);
                let key = (*i, n.to_array().map(|v| (v * 100.0).round() as i32));
                let vertex = *known.entry(key).or_insert_with(|| {
                    skin.positions.push(at[*i as usize]);
                    skin.normals.push(n);
                    skin.positions.len() as u32 - 1
                });
                skin.indices.push(vertex);
            }
        }
        skin
    }
}
