//! Draws 3D primitives into flat facets, and facets into the elements a motion scene draws.
use glam::{dvec2, DVec2, DVec3};
use kurbo::BezPath;

use super::prim3d::{Camera3D, Facet, FacetShape, Model, Prim3D, Role, LABEL_SIZE};
use super::scene::{Anchor, ElementSpec, Shape};
use super::tracks::{prop, Paint, Swatch, Value};

/// Sides used to draw a circle.
const ROUND: usize = 32;

fn basis(axis: DVec3) -> (DVec3, DVec3) {
    let a = axis.try_normalize().unwrap_or(DVec3::Z);
    let side = if a.z.abs() < 0.9 { DVec3::Z } else { DVec3::X };
    let u = a.cross(side).normalize();
    (u, a.cross(u))
}

fn ring(center: DVec3, u: DVec3, v: DVec3, radius: f64) -> Vec<DVec3> {
    (0..ROUND)
        .map(|i| {
            let a = std::f64::consts::TAU * i as f64 / ROUND as f64;
            center + (u * a.cos() + v * a.sin()) * radius
        })
        .collect()
}

/// The outline of a convex thing: the hull of its projected points (monotone chain).
fn hull(mut points: Vec<DVec2>) -> Vec<DVec2> {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup_by(|a, b| a.distance(*b) < 1e-9);
    if points.len() < 3 {
        return points;
    }
    let mut out: Vec<DVec2> = Vec::new();
    for pass in 0..2 {
        let start = out.len();
        for i in 0..points.len() {
            let p = if pass == 0 { points[i] } else { points[points.len() - 1 - i] };
            while out.len() >= start + 2 && (out[out.len() - 1] - out[out.len() - 2]).perp_dot(p - out[out.len() - 2]) <= 0.0 {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
    }
    out
}

pub(super) struct Painter {
    pub camera: Camera3D,
    pub far: f64,
    pub owner: usize,
    pub out: Vec<Facet>,
}

impl Painter {
    fn flat(&self, p: DVec3) -> DVec2 {
        self.camera.project(p, self.far).0
    }

    fn depth(&self, points: &[DVec3]) -> f64 {
        points.iter().map(|p| self.camera.view(*p).z).sum::<f64>() / points.len().max(1) as f64
    }

    fn push(&mut self, role: Role, shape: FacetShape, depth: f64, shade: f64) {
        self.out.push(Facet { owner: self.owner, shape, role, depth, shade });
    }

    fn face(&mut self, points: &[DVec3], normal: DVec3) {
        // Lit from the upper left, in front.
        let light = DVec3::new(-0.4, 0.7, 0.6).normalize();
        let shade = self.camera.view(normal.normalize_or_zero()).dot(light).abs();
        let flat = points.iter().map(|p| self.flat(*p)).collect();
        self.push(Role::Face, FacetShape::Polygon(flat), self.depth(points), shade);
    }

    fn line(&mut self, role: Role, points: &[DVec3], shade: f64) {
        let flat = points.iter().map(|p| self.flat(*p)).collect();
        self.push(role, FacetShape::Strokes(vec![flat]), self.depth(points), shade);
    }

    fn label(&mut self, text: &str, at: DVec3) {
        if !text.is_empty() {
            let p = self.flat(at);
            self.push(Role::Label, FacetShape::Label(text.to_string(), p), f64::MAX, 1.0);
        }
    }

    fn arrow(&mut self, role: Role, from: DVec3, to: DVec3) {
        let (a, b) = (self.flat(from), self.flat(to));
        self.push(role, FacetShape::Arrow(a, b), self.depth(&[from, to]), 1.0);
    }

    /// Marks along an axis at each unit, or every few units on a long one. They are drawn square
    /// to the axis on screen, so no view flattens them.
    fn ticks(&mut self, axis: DVec3, len: f64) {
        let (from, to) = (self.flat(DVec3::ZERO), self.flat(axis * len));
        // An axis seen nearly end on has no room for marks.
        if (to - from).length() < len * 0.25 {
            return;
        }
        let half = (to - from).normalize_or_zero().perp() * len * 0.03;
        let step = (len / 5.0).ceil().max(1.0);
        let marks: Vec<Vec<DVec2>> = (1..)
            .map(|k| f64::from(k) * step)
            // Clear of the arrow head.
            .take_while(|&at| at < len * 0.9)
            .map(|at| {
                let p = self.flat(axis * at);
                vec![p - half, p + half]
            })
            .collect();
        if !marks.is_empty() {
            let depth = self.depth(&[DVec3::ZERO, axis * len]);
            self.push(Role::Axis, FacetShape::Strokes(marks), depth, 1.0);
        }
    }

    /// A solid of two rings (or a ring and a point): filled outline, then each rim.
    fn solid(&mut self, rims: &[Vec<DVec3>], tip: Option<DVec3>) {
        let all: Vec<DVec3> = rims.iter().flatten().copied().chain(tip).collect();
        let outline = hull(all.iter().map(|p| self.flat(*p)).collect());
        let depth = self.depth(&all);
        self.push(Role::Face, FacetShape::Polygon(outline), depth, 0.5);
        for rim in rims {
            let mut closed = rim.clone();
            closed.extend(rim.first().copied());
            self.line(Role::Edge, &closed, 0.8);
        }
    }

    pub(super) fn paint(&mut self, model: &Model) {
        let label = model.label.as_deref().unwrap_or("");
        match &model.prim {
            Prim3D::Axes3D { len } => {
                for (axis, name) in [(DVec3::X, "x"), (DVec3::Y, "y"), (DVec3::Z, "z")] {
                    self.arrow(Role::Axis, DVec3::ZERO, axis * *len);
                    self.ticks(axis, *len);
                    self.label(name, axis * *len * 1.14);
                }
            }
            Prim3D::Vector3D { from, to } => {
                self.arrow(Role::Vector, *from, *to);
                self.label(label, *to + (*to - *from) * 0.12);
            }
            Prim3D::Sphere3D { center, radius } => {
                let c = self.flat(*center);
                let equator = ring(*center, DVec3::X, DVec3::Y, *radius);
                // A radius along the camera's right is never foreshortened. A lens widens the
                // outline past it, and off centre the equator can reach further still.
                let rim = (self.flat(*center + self.camera.right() * *radius) - c).length()
                    * self.camera.swell(*center, *radius, self.far);
                let r = equator.iter().map(|p| (self.flat(*p) - c).length()).fold(rim, f64::max);
                let disc = (0..ROUND)
                    .map(|i| {
                        let a = std::f64::consts::TAU * i as f64 / ROUND as f64;
                        c + dvec2(a.cos(), a.sin()) * r
                    })
                    .collect();
                let depth = self.depth(&[*center]);
                self.push(Role::Face, FacetShape::Polygon(disc), depth, 0.6);
                // The equator, near half solid and far half faint.
                let mid = self.camera.view(*center).z;
                for near in [false, true] {
                    let mut runs: Vec<Vec<DVec2>> = Vec::new();
                    for i in 0..ROUND {
                        let (a, b) = (equator[i], equator[(i + 1) % ROUND]);
                        if (self.camera.view((a + b) * 0.5).z >= mid) == near {
                            runs.push(vec![self.flat(a), self.flat(b)]);
                        }
                    }
                    let at = depth + if near { *radius } else { -*radius };
                    self.push(Role::Edge, FacetShape::Strokes(runs), at, if near { 0.8 } else { 0.3 });
                }
                self.label(label, *center + DVec3::Z * *radius * 1.3);
            }
            Prim3D::Cone3D { base, apex, radius } => {
                let (u, v) = basis(*apex - *base);
                self.solid(&[ring(*base, u, v, *radius)], Some(*apex));
                self.label(label, *apex + (*apex - *base) * 0.15);
            }
            Prim3D::Cylinder3D { from, to, radius } => {
                let (u, v) = basis(*to - *from);
                self.solid(&[ring(*from, u, v, *radius), ring(*to, u, v, *radius)], None);
                self.label(label, *to + (*to - *from).normalize_or_zero() * (*radius * 0.6));
            }
            Prim3D::Plane3D { center, normal, half } => {
                let (u, v) = basis(*normal);
                let at = |a: f64, b: f64| *center + (u * a + v * b) * *half;
                self.face(&[at(-1.0, -1.0), at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0)], *normal);
                let lines = [-0.5, 0.0, 0.5]
                    .iter()
                    .flat_map(|&k| [[at(k, -1.0), at(k, 1.0)], [at(-1.0, k), at(1.0, k)]])
                    .map(|seg| seg.map(|p| self.flat(p)).to_vec())
                    .collect();
                let depth = self.depth(&[*center]) + 1e-3;
                self.push(Role::Grid, FacetShape::Strokes(lines), depth, 0.5);
                self.label(label, at(1.15, 1.15));
            }
            Prim3D::ParametricCurve3D { points } => {
                self.line(Role::Curve, points, 1.0);
                if let Some(end) = points.last() {
                    self.label(label, *end + DVec3::Z * self.far * 0.08);
                }
            }
            Prim3D::ParametricSurface3D { cols, rows, points } => {
                let at = |i: usize, j: usize| points[j * (cols + 1) + i];
                if points.len() == (cols + 1) * (rows + 1) {
                    for j in 0..*rows {
                        for i in 0..*cols {
                            let quad = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
                            self.face(&quad, (quad[2] - quad[0]).cross(quad[3] - quad[1]));
                        }
                    }
                    self.label(label, at(*cols, *rows) + DVec3::Z * self.far * 0.12);
                }
            }
            Prim3D::Grid3D { half, step } => {
                let n = (half / step.max(half / 8.0).max(1e-6)).round().clamp(1.0, 8.0) as i32;
                let lines = (-n..=n)
                    .map(|k| f64::from(k) / f64::from(n) * half)
                    .flat_map(|k| {
                        [[DVec3::new(k, -half, 0.0), DVec3::new(k, *half, 0.0)], [DVec3::new(-half, k, 0.0), DVec3::new(*half, k, 0.0)]]
                    })
                    .map(|seg| seg.map(|p| self.flat(p)).to_vec())
                    .collect();
                // The floor is always behind what stands on it.
                self.push(Role::Grid, FacetShape::Strokes(lines), f64::MIN, 0.5);
            }
        }
    }
}

/// The scene element that draws a facet, and the opacity it comes to rest at. `None` for a shape
/// with nothing to draw.
pub fn facet_element(facet: &Facet, id: String, line: u32) -> Option<(ElementSpec, f64)> {
    let token = |name: &str| Value::Color(Paint::flat(Swatch::parse(name).unwrap_or(Swatch::FG)));
    let ink = match facet.role {
        Role::Grid => "line",
        Role::Axis => "muted",
        Role::Face | Role::Edge | Role::Vector => "accent",
        Role::Curve => "good",
        Role::Label => "fg",
    };
    let weight = match facet.role {
        Role::Grid => 1.0,
        Role::Axis | Role::Edge => 1.5,
        Role::Face => 1.0,
        _ => 3.0,
    };
    let mut set = vec![(prop::WEIGHT, Value::Scalar(weight)), (prop::STROKE, token(ink))];
    let mut rest = 1.0;
    let path = |runs: &[Vec<DVec2>], close: bool| {
        let mut path = BezPath::new();
        for run in runs.iter().filter(|r| r.len() > 1) {
            path.move_to((run[0].x, run[0].y));
            run[1..].iter().for_each(|p| path.line_to((p.x, p.y)));
            if close {
                path.close_path();
            }
        }
        (!path.elements().is_empty()).then_some(Shape::Path(path))
    };
    let shape = match &facet.shape {
        FacetShape::Polygon(points) => {
            set.push((prop::FILL, token("accent")));
            rest = 0.12 + 0.3 * facet.shade;
            path(std::slice::from_ref(points), true)?
        }
        FacetShape::Strokes(runs) => {
            rest = if facet.role == Role::Curve { 1.0 } else { 0.35 + 0.65 * facet.shade };
            path(runs, false)?
        }
        FacetShape::Arrow(a, b) => {
            set.push((prop::POS, Value::Vec2([a.x, a.y])));
            set.push((prop::END, Value::Vec2([b.x, b.y])));
            Shape::Line { arrow: true }
        }
        FacetShape::Label(text, p) => {
            set = vec![(prop::POS, Value::Vec2([p.x, p.y])), (prop::SIZE, Value::Scalar(LABEL_SIZE))];
            Shape::Text { text: text.clone(), anchor: Anchor::Middle }
        }
    };
    Some((ElementSpec { line, id, shape, set, on: None }, rest))
}
