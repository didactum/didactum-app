//! Closed, outward-wound triangle meshes built from a few numbers.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

use glam::{Quat, Vec2, Vec3};

const EPS: f32 = 1e-6;

/// Axis-aligned bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub const EMPTY: Self = Self { min: Vec3::INFINITY, max: Vec3::NEG_INFINITY };

    pub fn grow(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self { min: self.min.min(other.min), max: self.max.max(other.max) }
    }

    pub fn is_empty(&self) -> bool {
        self.min.x > self.max.x
    }

    pub fn center(&self) -> Vec3 {
        if self.is_empty() { Vec3::ZERO } else { (self.min + self.max) * 0.5 }
    }

    pub fn size(&self) -> Vec3 {
        if self.is_empty() { Vec3::ZERO } else { self.max - self.min }
    }

    /// Radius of the sphere around the box.
    pub fn radius(&self) -> f32 {
        self.size().length() * 0.5
    }

    pub fn contains(&self, p: Vec3, margin: f32) -> bool {
        p.cmpge(self.min - margin).all() && p.cmple(self.max + margin).all()
    }

    pub fn touches(&self, other: &Self, margin: f32) -> bool {
        self.min.cmple(other.max + margin).all() && other.min.cmple(self.max + margin).all()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub indices: Vec<u32>,
}

impl Mesh {
    fn vertex(&mut self, p: Vec3, n: Vec3) -> u32 {
        self.positions.push(p);
        self.normals.push(n.normalize_or_zero());
        (self.positions.len() - 1) as u32
    }

    /// Adds a triangle wound to agree with its vertex normals; one without area is dropped.
    fn triangle(&mut self, a: u32, b: u32, c: u32) {
        let p = |i: u32| self.positions[i as usize];
        let face = (p(b) - p(a)).cross(p(c) - p(a));
        if face.length_squared() < EPS * EPS * EPS {
            return;
        }
        let out: Vec3 = [a, b, c].iter().map(|i| self.normals[*i as usize]).sum();
        self.indices.extend(if face.dot(out) >= 0.0 { [a, b, c] } else { [a, c, b] });
    }

    /// A flat face through `corners`, in order around it.
    fn quad(&mut self, corners: [Vec3; 4], n: Vec3) {
        let [a, b, c, d] = corners.map(|p| self.vertex(p, n));
        self.triangle(a, b, c);
        self.triangle(a, c, d);
    }

    pub fn triangles(&self) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        self.indices.as_chunks::<3>().0.iter().map(|t| [t[0], t[1], t[2]].map(|i| self.positions[i as usize]))
    }

    pub fn bounds(&self) -> Aabb {
        let mut b = Aabb::EMPTY;
        self.positions.iter().for_each(|p| b.grow(*p));
        b
    }

    /// Enclosed volume. Positive when the faces point outward.
    pub fn signed_volume(&self) -> f32 {
        self.triangles().map(|[a, b, c]| a.dot(b.cross(c))).sum::<f32>() / 6.0
    }

    /// Every edge is shared by exactly two faces that run along it in opposite directions.
    /// Vertices split for hard edges are welded by position first.
    pub fn is_watertight(&self) -> bool {
        let scale = 1e4 / self.bounds().radius().max(EPS);
        let mut ids: HashMap<[i64; 3], usize> = HashMap::new();
        let welded: Vec<usize> = self
            .positions
            .iter()
            .map(|p| {
                let next = ids.len();
                *ids.entry((*p * scale).to_array().map(|v| v.round() as i64)).or_insert(next)
            })
            .collect();
        let mut edges: HashMap<(usize, usize), i32> = HashMap::new();
        for t in self.indices.as_chunks::<3>().0 {
            let t = [t[0], t[1], t[2]].map(|i| welded[i as usize]);
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                *edges.entry((a, b)).or_default() += 1;
            }
        }
        !edges.is_empty() && edges.iter().all(|((a, b), n)| *n == 1 && edges.get(&(*b, *a)) == Some(&1))
    }

    #[must_use]
    pub fn moved(mut self, turn: Quat, by: Vec3) -> Self {
        self.positions.iter_mut().for_each(|p| *p = turn * *p + by);
        self.normals.iter_mut().for_each(|n| *n = turn * *n);
        self
    }

    #[must_use]
    pub fn merged(mut self, other: &Self) -> Self {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        self.normals.extend_from_slice(&other.normals);
        self.indices.extend(other.indices.iter().map(|i| i + base));
        self
    }

    /// The same surface facing the other way: the wall of a cavity.
    #[must_use]
    pub fn inverted(mut self) -> Self {
        self.normals.iter_mut().for_each(|n| *n = -*n);
        self.indices.as_chunks_mut::<3>().0.iter_mut().for_each(|t| t.swap(1, 2));
        self
    }

    pub fn cuboid(size: Vec3) -> Self {
        let h = size * 0.5;
        let mut m = Self::default();
        for axis in 0..3 {
            for side in [-1.0f32, 1.0] {
                let mut n = Vec3::ZERO;
                n[axis] = side;
                let corner = |u: f32, v: f32| {
                    let mut p = Vec3::ZERO;
                    p[axis] = side * h[axis];
                    p[(axis + 1) % 3] = u * h[(axis + 1) % 3];
                    p[(axis + 2) % 3] = v * h[(axis + 2) % 3];
                    p
                };
                m.quad([corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)], n);
            }
        }
        m
    }

    /// Turns outlines around the Y axis. Each strip is `(radius, y)` points with their outward
    /// `(radial, y)` normals: smooth along the strip, a hard edge between strips.
    fn revolve(strips: &[Vec<(Vec2, Vec2)>], segments: usize) -> Self {
        let mut m = Self::default();
        let at = |p: Vec2, s: usize| {
            // The last column reuses the first angle, so the seam welds exactly.
            let (sin, cos) = (TAU * (s % segments) as f32 / segments as f32).sin_cos();
            Vec3::new(p.x * cos, p.y, -p.x * sin)
        };
        for strip in strips {
            let rings: Vec<Vec<u32>> = strip
                .iter()
                .map(|(p, n)| {
                    // A point on the axis is one vertex, not a ring of them.
                    let count = if p.x < EPS { 1 } else { segments };
                    (0..count).map(|s| m.vertex(at(*p, s), at(*n, s))).collect()
                })
                .collect();
            for pair in rings.windows(2) {
                let pick = |ring: &Vec<u32>, s: usize| ring[s % ring.len()];
                for s in 0..segments {
                    let (a, b) = (pick(&pair[0], s), pick(&pair[0], s + 1));
                    let (c, d) = (pick(&pair[1], s + 1), pick(&pair[1], s));
                    if pair[0].len() > 1 {
                        m.triangle(a, b, c);
                    }
                    if pair[1].len() > 1 {
                        m.triangle(a, c, d);
                    }
                }
            }
        }
        m
    }

    /// Turns a closed `(radius, y)` outline around the Y axis, with hard edges at its corners.
    /// Edges lying on the axis enclose no surface and are skipped.
    pub fn lathe(outline: &[Vec2], segments: usize) -> Self {
        let mut points: Vec<Vec2> = outline.iter().map(|p| Vec2::new(p.x.max(0.0), p.y)).collect();
        if signed_area(&points) < 0.0 {
            points.reverse();
        }
        let strips: Vec<_> = points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .filter(|(a, b)| a.distance(**b) > EPS && (a.x > EPS || b.x > EPS))
            .map(|(a, b)| {
                let along = *b - *a;
                let out = Vec2::new(along.y, -along.x).normalize_or_zero();
                vec![(*a, out), (*b, out)]
            })
            .collect();
        Self::revolve(&strips, segments.max(3))
    }

    /// A cylinder, a cone (`top` 0) or anything between.
    pub fn frustum(bottom: f32, top: f32, height: f32, segments: usize) -> Self {
        let h = height * 0.5;
        Self::lathe(
            &[Vec2::new(0.0, -h), Vec2::new(bottom, -h), Vec2::new(top, h), Vec2::new(0.0, h)],
            segments,
        )
    }

    pub fn cylinder(radius: f32, height: f32, segments: usize) -> Self {
        Self::frustum(radius, radius, height, segments)
    }

    pub fn cone(radius: f32, height: f32, segments: usize) -> Self {
        Self::frustum(radius, 0.0, height, segments)
    }

    /// A pipe, open at both ends.
    pub fn tube(outer: f32, inner: f32, height: f32, segments: usize) -> Self {
        let h = height * 0.5;
        Self::lathe(
            &[Vec2::new(inner, -h), Vec2::new(outer, -h), Vec2::new(outer, h), Vec2::new(inner, h)],
            segments,
        )
    }

    pub fn ellipsoid(radii: Vec3, segments: usize) -> Self {
        let segments = segments.max(6);
        let rows = (segments / 2).max(3);
        let strip = (0..=rows)
            .map(|r| {
                let (sin, cos) = (PI * r as f32 / rows as f32).sin_cos();
                let p = Vec2::new(if r % rows == 0 { 0.0 } else { sin }, -cos);
                (p, p)
            })
            .collect();
        let mut m = Self::revolve(&[strip], segments);
        m.positions.iter_mut().for_each(|p| *p *= radii);
        m.normals.iter_mut().for_each(|n| *n = (*n / radii.max(Vec3::splat(EPS))).normalize_or_zero());
        m
    }

    pub fn torus(ring: f32, pipe: f32, segments: usize) -> Self {
        let segments = segments.max(6);
        let around = (segments / 2).max(6);
        let strip = (0..=around)
            .map(|k| {
                let (sin, cos) = (TAU * (k % around) as f32 / around as f32).sin_cos();
                (Vec2::new(ring + pipe * cos, pipe * sin), Vec2::new(cos, sin))
            })
            .collect::<Vec<_>>();
        // Radial normals on the inside of the ring point at the axis, which `revolve` keeps.
        Self::revolve(&[strip], segments)
    }

    /// A front-view `(x, y)` outline given thickness along Z. `None` when it crosses itself.
    pub fn extrude(outline: &[Vec2], depth: f32) -> Option<Self> {
        let mut points: Vec<Vec2> = Vec::with_capacity(outline.len());
        for p in outline {
            if points.last().is_none_or(|q| q.distance(*p) > EPS) {
                points.push(*p);
            }
        }
        if points.len() > 1 && points[0].distance(points[points.len() - 1]) <= EPS {
            points.pop();
        }
        if signed_area(&points) < 0.0 {
            points.reverse();
        }
        let faces = triangulate(&points)?;
        let h = depth * 0.5;
        let mut m = Self::default();
        for side in [-1.0f32, 1.0] {
            let ids: Vec<u32> = points.iter().map(|p| m.vertex(p.extend(side * h), Vec3::Z * side)).collect();
            faces.iter().for_each(|f| m.triangle(ids[f[0]], ids[f[1]], ids[f[2]]));
        }
        for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
            let along = *b - *a;
            let out = Vec3::new(along.y, -along.x, 0.0);
            m.quad([a.extend(-h), b.extend(-h), b.extend(h), a.extend(h)], out);
        }
        Some(m)
    }

    /// A spur gear standing on the Y axis with a tooth centred on +X. `radius` is the pitch
    /// radius, where two gears that mesh meet; `bore` 0 leaves it solid.
    pub fn gear(teeth: usize, radius: f32, bore: f32, height: f32) -> Self {
        let teeth = teeth.max(4);
        let pitch = TAU / teeth as f32;
        let addendum = (PI * radius / teeth as f32 * 0.6).min(radius * 0.3);
        let (tip, root) = (radius + addendum * 0.9, radius - addendum);
        let bore = bore.clamp(0.0, root * 0.85);
        let h = height * 0.5;
        // Fractions of a pitch: the foot, tip, tip and foot of one tooth.
        let corners = [(-0.3, root), (-0.1, tip), (0.1, tip), (0.3, root)];
        let loops: Vec<(Vec3, Vec3)> = (0..teeth)
            .flat_map(|t| corners.map(|(at, r)| ((t as f32 + at) * pitch, r)))
            .map(|(angle, r)| {
                let (sin, cos) = angle.sin_cos();
                let dir = Vec3::new(cos, 0.0, -sin);
                (dir * r, dir)
            })
            .collect();
        let up = Vec3::Y * h;
        let mut m = Self::default();
        let count = loops.len();
        for side in [-1.0f32, 1.0] {
            let n = Vec3::Y * side;
            let rim: Vec<u32> = loops.iter().map(|(p, _)| m.vertex(*p + up * side, n)).collect();
            let hub: Vec<u32> = if bore > EPS {
                loops.iter().map(|(_, d)| m.vertex(*d * bore + up * side, n)).collect()
            } else {
                vec![m.vertex(up * side, n)]
            };
            for i in 0..count {
                let j = (i + 1) % count;
                m.triangle(rim[i], rim[j], hub[i % hub.len()]);
                if hub.len() > 1 {
                    m.triangle(rim[j], hub[j], hub[i]);
                }
            }
        }
        for i in 0..count {
            let ((a, da), (b, db)) = (loops[i], loops[(i + 1) % count]);
            m.quad([a - up, b - up, b + up, a + up], (b - a).cross(Vec3::Y));
            if bore > EPS {
                let (a, b) = (da * bore, db * bore);
                m.quad([a - up, b - up, b + up, a + up], -(da + db));
            }
        }
        m
    }
}

fn signed_area(points: &[Vec2]) -> f32 {
    points.iter().zip(points.iter().cycle().skip(1)).map(|(a, b)| a.perp_dot(*b)).sum::<f32>() * 0.5
}

/// Ear clipping for a simple counter-clockwise outline.
fn triangulate(points: &[Vec2]) -> Option<Vec<[usize; 3]>> {
    if points.len() < 3 || signed_area(points).abs() < EPS {
        return None;
    }
    let mut left: Vec<usize> = (0..points.len()).collect();
    let mut out = Vec::with_capacity(points.len() - 2);
    while left.len() > 3 {
        let n = left.len();
        let ear = (0..n).find(|&i| {
            let ids = [left[(i + n - 1) % n], left[i], left[(i + 1) % n]];
            let [a, b, c] = ids.map(|k| points[k]);
            let turn = |p: Vec2, q: Vec2, r: Vec2| (q - p).perp_dot(r - p);
            turn(a, b, c) > EPS * EPS
                && !left.iter().filter(|k| !ids.contains(k)).any(|k| {
                    let p = points[*k];
                    turn(a, b, p) >= 0.0 && turn(b, c, p) >= 0.0 && turn(c, a, p) >= 0.0
                })
        })?;
        out.push([left[(ear + n - 1) % n], left[ear], left[(ear + 1) % n]]);
        left.remove(ear);
    }
    out.push([left[0], left[1], left[2]]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_primitive_is_closed_outward_and_the_size_it_says() {
        let l = [(0.0, 0.0), (2.0, 0.0), (2.0, 1.0), (1.0, 1.0), (1.0, 2.0), (0.0, 2.0)].map(|(x, y)| Vec2::new(x, y));
        let backwards: Vec<Vec2> = l.iter().rev().copied().collect();
        let cases: Vec<(&str, Mesh, f32)> = vec![
            ("box", Mesh::cuboid(Vec3::new(1.0, 2.0, 3.0)), 6.0),
            ("cylinder", Mesh::cylinder(1.0, 2.0, 64), TAU),
            ("cone", Mesh::cone(1.0, 3.0, 64), PI),
            ("tube", Mesh::tube(1.0, 0.5, 2.0, 64), TAU * 0.75),
            ("ellipsoid", Mesh::ellipsoid(Vec3::new(1.0, 2.0, 0.5), 64), 4.0 / 3.0 * PI),
            ("torus", Mesh::torus(2.0, 0.5, 64), 2.0 * PI * PI * 2.0 * 0.25),
            ("extrude", Mesh::extrude(&l, 0.5).unwrap(), 1.5),
            ("extrude, clockwise", Mesh::extrude(&backwards, 0.5).unwrap(), 1.5),
            ("gear", Mesh::gear(20, 1.0, 0.3, 0.5), PI * 0.91 * 0.5),
            ("solid gear", Mesh::gear(9, 1.0, 0.0, 0.5), PI * 0.5),
        ];
        for (name, mesh, volume) in &cases {
            assert!(mesh.is_watertight(), "{name} leaks");
            let got = mesh.signed_volume();
            assert!((got / volume - 1.0).abs() < 0.12, "{name}: volume {got}, wanted {volume}");
            assert_eq!(mesh.positions.len(), mesh.normals.len());
            assert!(mesh.normals.iter().all(|n| (n.length() - 1.0).abs() < 1e-3), "{name}: unit normals");
            assert!(mesh.clone().inverted().is_watertight() && mesh.clone().inverted().signed_volume() < 0.0, "{name}");
        }
        let hollow = Mesh::cuboid(Vec3::splat(2.0)).merged(&Mesh::cuboid(Vec3::ONE).inverted());
        assert!(hollow.is_watertight() && (hollow.signed_volume() - 7.0).abs() < 1e-4);
        let bow_tie = [(0.0, 0.0), (1.0, 1.0), (1.0, 0.0), (0.0, 1.0)].map(|(x, y)| Vec2::new(x, y));
        assert!(Mesh::extrude(&bow_tie, 1.0).is_none(), "an outline that crosses itself has no inside");
        let mut open = Mesh::cuboid(Vec3::ONE);
        open.indices.truncate(30);
        assert!(!open.is_watertight(), "a missing face is a leak");
    }
}
