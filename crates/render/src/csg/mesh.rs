//! Closed, indexed triangle meshes and the checks that keep them closed.

use glam::{DAffine3, DVec3};
use std::collections::HashMap;
use std::f64::consts::TAU;

/// Triangles wind counter-clockwise seen from outside.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mesh {
    pub positions: Vec<DVec3>,
    pub triangles: Vec<[u32; 3]>,
}

/// What a surface is, independent of its shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Topology {
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    /// Pieces that share no vertex.
    pub components: usize,
    /// Every edge has exactly one face on each side, winding opposite ways.
    pub edge_manifold: bool,
    /// The faces around every vertex form one fan.
    pub vertex_manifold: bool,
}

impl Topology {
    /// `V - E + F`: 2 for each ball, less 2 for each hole through it.
    pub fn euler(&self) -> i64 {
        self.vertices as i64 - self.edges as i64 + self.faces as i64
    }

    /// Holes through the solid, counted over all pieces. A void inside counts as a piece.
    pub fn genus(&self) -> i64 {
        (2 * self.components as i64 - self.euler()) / 2
    }
}

impl Mesh {
    /// Centred on the origin.
    pub fn cuboid(size: DVec3) -> Self {
        let h = size / 2.0;
        let positions = (0..8)
            .map(|i| DVec3::new(
                if i & 1 == 0 { -h.x } else { h.x },
                if i & 2 == 0 { -h.y } else { h.y },
                if i & 4 == 0 { -h.z } else { h.z },
            ))
            .collect();
        let quads = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let triangles = quads.iter().flat_map(|q| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]]).collect();
        Self { positions, triangles }
    }

    /// Along z, centred on the origin.
    pub fn cylinder(radius: f64, height: f64, segments: usize) -> Self {
        Self::cone(radius, radius, height, segments)
    }

    /// A regular prism with `sides` corners at distance `radius` from its axis.
    pub fn prism(sides: usize, radius: f64, height: f64) -> Self {
        Self::cone(radius, radius, height, sides)
    }

    /// Along z, centred on the origin. A zero `top` or `bottom` radius is a point.
    pub fn cone(bottom: f64, top: f64, height: f64, segments: usize) -> Self {
        let n = segments.max(3) as u32;
        let mut mesh = Self::default();
        let mut ring = |r: f64, z: f64| -> Vec<u32> {
            let first = mesh.positions.len() as u32;
            if r <= 0.0 {
                mesh.positions.push(DVec3::new(0.0, 0.0, z));
                return vec![first; n as usize];
            }
            mesh.positions.extend((0..n).map(|i| around(r, i, n).extend(z)));
            (first..first + n).collect()
        };
        let (low, high) = (ring(bottom, -height / 2.0), ring(top, height / 2.0));
        for i in 0..n as usize {
            let j = (i + 1) % n as usize;
            mesh.push_face([low[i], low[j], high[j]]);
            mesh.push_face([low[i], high[j], high[i]]);
        }
        for i in 1..n as usize - 1 {
            mesh.push_face([low[0], low[i + 1], low[i]]);
            mesh.push_face([high[0], high[i], high[i + 1]]);
        }
        mesh
    }

    /// `segments` around, half as many from pole to pole.
    pub fn sphere(radius: f64, segments: usize) -> Self {
        let n = segments.max(4) as u32;
        let rings = (n / 2).max(2);
        let mut mesh = Self::default();
        mesh.positions.push(DVec3::new(0.0, 0.0, -radius));
        for k in 1..rings {
            // Measured from the equator, so the middle ring lies on it exactly.
            let lat = (f64::from(k) - f64::from(rings) / 2.0) * TAU / 2.0 / f64::from(rings);
            mesh.positions.extend((0..n).map(|i| around(radius * lat.cos(), i, n).extend(radius * lat.sin())));
        }
        mesh.positions.push(DVec3::new(0.0, 0.0, radius));
        let last = mesh.positions.len() as u32 - 1;
        let at = |k: u32, i: u32| match k {
            0 => 0,
            k if k == rings => last,
            k => 1 + (k - 1) * n + i % n,
        };
        for k in 0..rings {
            for i in 0..n {
                mesh.push_face([at(k, i), at(k, i + 1), at(k + 1, i + 1)]);
                mesh.push_face([at(k, i), at(k + 1, i + 1), at(k + 1, i)]);
            }
        }
        mesh
    }

    /// Adds a face unless two of its corners are one vertex.
    pub fn push_face(&mut self, t: [u32; 3]) {
        if t[0] != t[1] && t[1] != t[2] && t[2] != t[0] {
            self.triangles.push(t);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    pub fn corners(&self) -> impl Iterator<Item = [DVec3; 3]> + '_ {
        self.triangles.iter().map(|t| t.map(|i| self.positions[i as usize]))
    }

    /// Moved by a rigid placement (no mirroring).
    pub fn placed(mut self, by: &DAffine3) -> Self {
        for p in &mut self.positions {
            *p = by.transform_point3(*p);
        }
        self
    }

    /// Both meshes side by side, without joining them.
    pub fn with(mut self, other: &Mesh) -> Self {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        self.triangles.extend(other.triangles.iter().map(|t| t.map(|i| i + base)));
        self
    }

    /// The least and greatest corner; both zero when empty.
    pub fn bounds(&self) -> (DVec3, DVec3) {
        let mut points = self.positions.iter().copied();
        let Some(first) = points.next() else { return (DVec3::ZERO, DVec3::ZERO) };
        points.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)))
    }

    /// Drops vertices no face uses.
    pub fn compacted(mut self) -> Self {
        let mut new_index = vec![u32::MAX; self.positions.len()];
        let mut kept = Vec::new();
        for i in self.triangles.iter_mut().flatten() {
            let slot = &mut new_index[*i as usize];
            if *slot == u32::MAX {
                *slot = kept.len() as u32;
                kept.push(self.positions[*i as usize]);
            }
            *i = *slot;
        }
        self.positions = kept;
        self
    }

    pub fn topology(&self) -> Topology {
        let mut directed: HashMap<[u32; 2], usize> = HashMap::new();
        let mut pieces = Groups::new(self.positions.len());
        for t in &self.triangles {
            for k in 0..3 {
                *directed.entry([t[k], t[(k + 1) % 3]]).or_default() += 1;
                pieces.join(t[0], t[k]);
            }
        }
        let edge_manifold = directed.iter().all(|([a, b], n)| *n == 1 && directed.get(&[*b, *a]) == Some(&1));
        let edges = directed.keys().filter(|[a, b]| a < b || !directed.contains_key(&[*b, *a])).count();

        let mut used = vec![0usize; self.positions.len()];
        for i in self.triangles.iter().flatten() {
            used[*i as usize] += 1;
        }
        // Walk each vertex's fan once; a second fan leaves corners over.
        let mut next: HashMap<[u32; 2], u32> = HashMap::new();
        for t in &self.triangles {
            for k in 0..3 {
                next.insert([t[k], t[(k + 1) % 3]], t[(k + 2) % 3]);
            }
        }
        let mut start = vec![u32::MAX; self.positions.len()];
        for t in &self.triangles {
            for k in 0..3 {
                start[t[k] as usize] = t[(k + 1) % 3];
            }
        }
        let vertex_manifold = edge_manifold
            && (0..self.positions.len() as u32).filter(|v| used[*v as usize] > 0).all(|v| {
                let first = start[v as usize];
                let (mut at, mut seen) = (first, 0);
                while let Some(to) = next.get(&[v, at]) {
                    seen += 1;
                    at = *to;
                    if at == first || seen > used[v as usize] {
                        break;
                    }
                }
                seen == used[v as usize]
            });
        let mut roots: Vec<u32> =
            (0..self.positions.len() as u32).filter(|v| used[*v as usize] > 0).map(|v| pieces.root(v)).collect();
        let vertices = roots.len();
        roots.sort_unstable();
        roots.dedup();
        Topology {
            vertices,
            edges,
            faces: self.triangles.len(),
            components: roots.len(),
            edge_manifold,
            vertex_manifold,
        }
    }

    /// Closed, consistently wound, one fan per vertex, and an Euler characteristic a set of closed
    /// surfaces can have.
    pub fn is_watertight_manifold(&self) -> bool {
        let t = self.topology();
        !self.is_empty()
            && t.edge_manifold
            && t.vertex_manifold
            && t.euler() % 2 == 0
            && t.euler() <= 2 * t.components as i64
            && self.positions.iter().all(|p| p.is_finite())
    }

    /// Joins vertices at exactly the same place.
    pub(crate) fn welded(&self) -> Self {
        let mut first: HashMap<[u64; 3], u32> = HashMap::new();
        let ids: Vec<u32> = self
            .positions
            .iter()
            .enumerate()
            // Adding zero turns -0.0 into 0.0.
            .map(|(i, p)| *first.entry((*p + DVec3::ZERO).to_array().map(f64::to_bits)).or_insert(i as u32))
            .collect();
        let mut out = Self { positions: self.positions.clone(), triangles: Vec::with_capacity(self.triangles.len()) };
        for t in &self.triangles {
            out.push_face(t.map(|i| ids[i as usize]));
        }
        out
    }

    /// Gives solids that only touch, at a point or along an edge, vertices of their own, so each is
    /// a manifold. Faces keep their order.
    pub(crate) fn with_touching_parts_separated(self) -> Self {
        let mut around_edge: HashMap<[u32; 2], Vec<(u32, bool)>> = HashMap::new();
        let mut order: Vec<[u32; 2]> = Vec::new();
        for (f, t) in self.triangles.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                let key = [a.min(b), a.max(b)];
                let faces = around_edge.entry(key).or_default();
                if faces.is_empty() {
                    order.push(key);
                }
                faces.push((f as u32, a < b));
            }
        }
        // One node per face corner; corners across a paired edge are the same vertex.
        let mut corners = Groups::new(self.triangles.len() * 3);
        let corner = |f: u32, v: u32| {
            let k = self.triangles[f as usize].iter().position(|i| *i == v).unwrap_or(0);
            f * 3 + k as u32
        };
        for key in order {
            let faces = &around_edge[&key];
            for (f, g) in self.pairs_around(key, faces) {
                for v in key {
                    corners.join(corner(f, v), corner(g, v));
                }
            }
        }
        let mut vertex_of: HashMap<u32, u32> = HashMap::new();
        let mut out = Self::default();
        for (f, t) in self.triangles.iter().enumerate() {
            let mut face = [0u32; 3];
            for (k, slot) in face.iter_mut().enumerate() {
                let root = corners.root((f * 3 + k) as u32);
                *slot = *vertex_of.entry(root).or_insert_with(|| {
                    out.positions.push(self.positions[t[k] as usize]);
                    out.positions.len() as u32 - 1
                });
            }
            out.triangles.push(face);
        }
        out
    }

    /// Which faces bound the same wedge of material at an edge.
    fn pairs_around(&self, [a, b]: [u32; 2], faces: &[(u32, bool)]) -> Vec<(u32, u32)> {
        if let [(f, _), (g, _)] = faces {
            return vec![(*f, *g)];
        }
        let (pa, pb) = (self.positions[a as usize], self.positions[b as usize]);
        let axis = (pb - pa).normalize_or_zero();
        let u = axis.any_orthonormal_vector();
        let v = axis.cross(u);
        let mut sorted: Vec<(f64, u32, bool)> = faces
            .iter()
            .map(|&(f, forward)| {
                let apex = self.triangles[f as usize].iter().copied().find(|i| *i != a && *i != b).unwrap_or(a);
                let d = self.positions[apex as usize] - pa;
                (d.dot(v).atan2(d.dot(u)), f, forward)
            })
            .collect();
        sorted.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
        // Turning counter-clockwise about the axis, a face whose edge runs backward has its material
        // ahead of it, up to the next face, whose edge runs forward.
        let n = sorted.len();
        (0..n)
            .filter(|i| !sorted[*i].2 && sorted[(*i + 1) % n].2)
            .map(|i| (sorted[i].1, sorted[(i + 1) % n].1))
            .collect()
    }
}

/// A point on a circle; the quarter turns are exact, so round solids meet flat ones cleanly.
fn around(r: f64, i: u32, n: u32) -> glam::DVec2 {
    let i = i % n;
    if (4 * i).is_multiple_of(n) {
        return match 4 * i / n {
            0 => glam::DVec2::new(r, 0.0),
            1 => glam::DVec2::new(0.0, r),
            2 => glam::DVec2::new(-r, 0.0),
            _ => glam::DVec2::new(0.0, -r),
        };
    }
    let (s, c) = (TAU * f64::from(i) / f64::from(n)).sin_cos();
    glam::DVec2::new(r * c, r * s)
}

/// Union-find with path halving.
pub(crate) struct Groups(Vec<u32>);

impl Groups {
    pub(crate) fn new(n: usize) -> Self {
        Self((0..n as u32).collect())
    }

    pub(crate) fn root(&mut self, mut i: u32) -> u32 {
        while self.0[i as usize] != i {
            let up = self.0[self.0[i as usize] as usize];
            self.0[i as usize] = up;
            i = up;
        }
        i
    }

    pub(crate) fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.root(a), self.root(b));
        // The lower index stays the root, so the result does not depend on the order of joins.
        self.0[a.max(b) as usize] = a.min(b);
    }
}
