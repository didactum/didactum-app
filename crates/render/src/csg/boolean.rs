//! Union, difference and intersection of closed meshes.
//!
//! 1. Every edge of one solid is tested against every nearby face of the other with exact
//!    predicates. Each crossing becomes one shared vertex.
//! 2. Every edge and every cut line is split at the vertices that lie on it, by one rule for all
//!    faces, so neighbours always agree on their common border.
//! 3. Each face is retriangulated along its cuts. Faces of the two solids that lie in one plane are
//!    retriangulated together, so flush contact is ordinary, not a special case.
//! 4. The cuts divide each surface into patches. One winding number decides a whole patch.
//!
//! The result is checked before it is returned. If two surfaces graze so closely that the vertices
//! cannot be told apart, the second solid is moved by a few millionths of its size and tried again;
//! a cracked mesh is never returned.

use super::mesh::Groups;
use super::planar::{Outline, Turns};
use super::predicates::{in_triangle, orient3d, segment_crossing, winding_number, Projection};
use super::{measure_mesh, CsgError, Mesh, MAX_TRIANGLES};
use glam::{DVec2, DVec3};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolOp {
    Union,
    /// The first solid without the second.
    Difference,
    Intersection,
}

pub fn union(a: &Mesh, b: &Mesh) -> Result<Mesh, CsgError> {
    boolean(a, b, BoolOp::Union)
}

pub fn difference(a: &Mesh, b: &Mesh) -> Result<Mesh, CsgError> {
    boolean(a, b, BoolOp::Difference)
}

pub fn intersection(a: &Mesh, b: &Mesh) -> Result<Mesh, CsgError> {
    boolean(a, b, BoolOp::Intersection)
}

/// Combines two closed solids. An empty result is an empty mesh, not an error.
pub fn boolean(a: &Mesh, b: &Mesh, op: BoolOp) -> Result<Mesh, CsgError> {
    for mesh in [a, b] {
        if mesh.positions.iter().any(|p| !p.is_finite()) {
            return Err(CsgError::BadNumber);
        }
        if mesh.triangles.len() > MAX_TRIANGLES {
            return Err(CsgError::TooDetailed(mesh.triangles.len()));
        }
        if !mesh.is_empty() && !mesh.is_watertight_manifold() {
            return Err(CsgError::NotClosed);
        }
    }
    let (a_box, b_box) = (a.bounds(), b.bounds());
    let reach = [a_box.0, a_box.1, b_box.0, b_box.1].iter().map(|p| p.abs().max_element()).fold(0.0, f64::max);
    if a.is_empty() || b.is_empty() || !boxes_meet(a_box, b_box, reach * 1e-6) {
        return Ok(match op {
            BoolOp::Union => a.clone().with(b),
            BoolOp::Difference => a.clone(),
            BoolOp::Intersection => Mesh::default(),
        });
    }

    let (va, vb) = (measure_mesh(a).volume, measure_mesh(b).volume);
    let slack = 1e-5 * reach.powi(3) + 1e-6 * (va + vb);
    // A direction no designed face is square to.
    let nudge = DVec3::new(0.3651, -0.5477, 0.7528) * reach * 2e-6;
    for attempt in 0..6 {
        let moved = Mesh {
            positions: b.positions.iter().map(|p| *p + nudge * f64::from(attempt)).collect(),
            triangles: b.triangles.clone(),
        };
        let Ok(solid) = Arrangement::new(a, &moved, reach).and_then(|mut it| it.combine(op)) else { continue };
        let volume = measure_mesh(&solid).volume;
        let plausible = match op {
            BoolOp::Union => volume >= va.max(vb) - slack && volume <= va + vb + slack,
            BoolOp::Difference => volume >= va - vb - slack && volume <= va + slack,
            BoolOp::Intersection => volume >= -slack && volume <= va.min(vb) + slack,
        };
        if plausible && (solid.is_empty() || solid.is_watertight_manifold()) {
            return if solid.triangles.len() > MAX_TRIANGLES {
                Err(CsgError::TooDetailed(solid.triangles.len()))
            } else {
                Ok(solid)
            };
        }
    }
    Err(CsgError::Unresolved)
}

fn boxes_meet(a: (DVec3, DVec3), b: (DVec3, DVec3), gap: f64) -> bool {
    (a.0 - gap).cmple(b.1).all() && (b.0 - gap).cmple(a.1).all()
}

/// Every vertex of both solids and every crossing, each once.
struct Points {
    at: Vec<DVec3>,
    cells: HashMap<[i64; 3], Vec<u32>>,
    /// Points closer than this are one point.
    tolerance: f64,
}

impl Points {
    fn cell(&self, p: DVec3) -> [i64; 3] {
        (p / (2.0 * self.tolerance)).floor().to_array().map(|v| v as i64)
    }

    fn id(&mut self, p: DVec3) -> u32 {
        let [x, y, z] = self.cell(p);
        let mut best: Option<(f64, u32)> = None;
        for n in 0..27 {
            let near = [x + n % 3 - 1, y + n / 3 % 3 - 1, z + n / 9 - 1];
            for &i in self.cells.get(&near).into_iter().flatten() {
                let d = self.at[i as usize].distance(p);
                if d <= self.tolerance && best.is_none_or(|(least, _)| d < least) {
                    best = Some((d, i));
                }
            }
        }
        if let Some((_, i)) = best {
            return i;
        }
        let i = self.at.len() as u32;
        self.at.push(p);
        self.cells.entry([x, y, z]).or_default().push(i);
        i
    }
}

struct Face {
    v: [u32; 3],
    /// 0 for the first solid, 1 for the second.
    solid: usize,
    low: DVec3,
    high: DVec3,
    normal: DVec3,
}

struct Arrangement {
    points: Points,
    faces: Vec<Face>,
    /// Faces that are retriangulated together.
    planes: Groups,
    /// Cut lines, with the face each lies on.
    cuts: Vec<(u32, [u32; 2])>,
}

impl Arrangement {
    fn new(a: &Mesh, b: &Mesh, reach: f64) -> Result<Self, CsgError> {
        // Corners go on a grid of a few hundred-millionths of the scene, so 0.1 + 0.2 meets 0.3.
        let grid = 2f64.powi(reach.max(f64::MIN_POSITIVE).log2().ceil() as i32 - 26);
        if !grid.is_normal() {
            return Err(CsgError::BadNumber);
        }
        let mut points = Points { at: Vec::new(), cells: HashMap::new(), tolerance: 8.0 * grid };
        let mut faces = Vec::new();
        for (solid, mesh) in [a, b].into_iter().enumerate() {
            let ids: Vec<u32> =
                mesh.positions.iter().map(|p| points.id((*p / grid).round() * grid + DVec3::ZERO)).collect();
            for t in &mesh.triangles {
                let v = t.map(|i| ids[i as usize]);
                if v[0] == v[1] || v[1] == v[2] || v[2] == v[0] {
                    continue;
                }
                let [p, q, r] = v.map(|i| points.at[i as usize]);
                faces.push(Face {
                    v,
                    solid,
                    low: p.min(q).min(r),
                    high: p.max(q).max(r),
                    normal: (q - p).cross(r - p).normalize_or_zero(),
                });
            }
        }
        let planes = Groups::new(faces.len());
        let mut it = Self { points, faces, planes, cuts: Vec::new() };
        it.cross_faces(3.0 * grid);
        Ok(it)
    }

    fn cross_faces(&mut self, flat: f64) {
        let split = self.faces.iter().position(|f| f.solid == 1).unwrap_or(self.faces.len());
        let gap = self.points.tolerance;
        // Sorted along x, so a face only meets those its own extent can reach.
        let mut second: Vec<usize> = (split..self.faces.len()).collect();
        second.sort_by(|i, j| self.faces[*i].low.x.total_cmp(&self.faces[*j].low.x).then(i.cmp(j)));
        for i in 0..split {
            for &j in &second {
                let (f, g) = (&self.faces[i], &self.faces[j]);
                if g.low.x > f.high.x + gap {
                    break;
                }
                if !boxes_meet((f.low, f.high), (g.low, g.high), gap) {
                    continue;
                }
                let (p, q) = (self.corners(i), self.corners(j));
                let flush = |n: DVec3, o: DVec3, others: [DVec3; 3]| others.iter().all(|c| n.dot(*c - o).abs() <= flat);
                if f.normal.dot(g.normal).abs() > 0.9 && flush(f.normal, p[0], q) && flush(g.normal, q[0], p) {
                    self.overlay(i, j);
                } else {
                    self.cut(i, j);
                }
            }
        }
    }

    fn corners(&self, face: usize) -> [DVec3; 3] {
        self.faces[face].v.map(|i| self.points.at[i as usize])
    }

    /// Two faces in one plane: mark where their borders cross and treat them as one region.
    fn overlay(&mut self, i: usize, j: usize) {
        self.planes.join(i as u32, j as u32);
        let view = Projection::of(self.faces[i].normal);
        for (p, q) in self.ordered(i) {
            for (a, b) in self.ordered(j) {
                if let Some(t) = segment_crossing(view.apply(p), view.apply(q), view.apply(a), view.apply(b)) {
                    self.points.id(p.lerp(q, t));
                }
            }
        }
    }

    /// Two faces at an angle: the line where they meet is a cut in both.
    fn cut(&mut self, i: usize, j: usize) {
        let mut met: Vec<DVec3> = Vec::new();
        for (edges_of, face) in [(i, j), (j, i)] {
            let triangle = self.corners(face);
            for (p, q) in self.ordered(edges_of) {
                edge_meets_triangle(p, q, triangle, &mut met);
            }
        }
        let mut ids: Vec<u32> = met.into_iter().map(|p| self.points.id(p)).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut longest: Option<(f64, [u32; 2])> = None;
        for (n, a) in ids.iter().enumerate() {
            for b in &ids[n + 1..] {
                let d = self.points.at[*a as usize].distance(self.points.at[*b as usize]);
                if longest.is_none_or(|(most, _)| d > most) {
                    longest = Some((d, [*a, *b]));
                }
            }
        }
        if let Some((_, line)) = longest {
            self.cuts.push((i as u32, line));
            self.cuts.push((j as u32, line));
        }
    }

    /// A face's sides, each from its lower id to its higher, so both faces at an edge compute a
    /// crossing from the same two numbers in the same order.
    fn ordered(&self, face: usize) -> [(DVec3, DVec3); 3] {
        let v = self.faces[face].v;
        [[v[0], v[1]], [v[1], v[2]], [v[2], v[0]]]
            .map(|[a, b]| [a.min(b), a.max(b)].map(|i| self.points.at[i as usize]))
            .map(|[a, b]| (a, b))
    }

    /// The faces of both solids, cut where they meet, with how each solid winds around them.
    fn pieces(&mut self) -> Result<Vec<([u32; 3], Turns)>, CsgError> {
        let mut splitter = Splitter::new(&self.points);
        let mut regions: Vec<(u32, Outline)> = Vec::new();
        let mut region_of: HashMap<u32, usize> = HashMap::new();
        let mut cuts_on: HashMap<u32, Vec<[u32; 2]>> = HashMap::new();
        for (face, line) in &self.cuts {
            cuts_on.entry(*face).or_default().push(*line);
        }
        for (i, face) in self.faces.iter().enumerate() {
            let root = self.planes.root(i as u32);
            let at = *region_of.entry(root).or_insert_with(|| {
                regions.push((root, Outline::default()));
                regions.len() - 1
            });
            let outline = &mut regions[at].1;
            let turns = if face.solid == 0 { [1, 0] } else { [0, 1] };
            for k in 0..3 {
                splitter.split(face.v[k], face.v[(k + 1) % 3], |a, b| outline.add(a, b, turns));
            }
            for [a, b] in cuts_on.get(&(i as u32)).into_iter().flatten() {
                splitter.split(*a, *b, |a, b| outline.add(a, b, [0, 0]));
            }
        }
        let mut out = Vec::new();
        for (root, outline) in &regions {
            let view = Projection::of(self.faces[*root as usize].normal);
            out.extend(outline.triangulate(|i| view.apply(self.points.at[i as usize]))?);
        }
        Ok(out)
    }

    fn combine(&mut self, op: BoolOp) -> Result<Mesh, CsgError> {
        let pieces = self.pieces()?;
        if pieces.iter().any(|(_, w)| w.iter().any(|n| n.abs() > 1)) {
            return Err(CsgError::Unresolved);
        }
        let inside_other = self.classify(&pieces);
        let mut out = Mesh { positions: self.points.at.clone(), triangles: Vec::new() };
        for (n, (v, [a, b])) in pieces.iter().enumerate() {
            let inside = inside_other[n];
            // The way the kept face must turn; 0 drops it.
            let turn = match (op, *a, *b) {
                (BoolOp::Union, a, 0) if !inside => a,
                (BoolOp::Union, 0, b) if !inside => b,
                (BoolOp::Intersection, a, 0) if inside => a,
                (BoolOp::Intersection, 0, b) if inside => b,
                (BoolOp::Difference, a, 0) if !inside => a,
                (BoolOp::Difference, 0, b) if inside => -b,
                (_, _, 0) | (_, 0, _) => 0,
                // In one plane: the solids are on the same side, or back to back.
                (BoolOp::Union | BoolOp::Intersection, a, b) if a == b => a,
                (BoolOp::Difference, a, b) if a != b => a,
                _ => 0,
            };
            match turn {
                1 => out.push_face(*v),
                -1 => out.push_face([v[0], v[2], v[1]]),
                _ => {}
            }
        }
        let out = out.compacted();
        Ok(if out.is_empty() || out.is_watertight_manifold() { out } else { out.with_touching_parts_separated() })
    }

    /// For each piece that belongs to one solid only: whether it lies inside the other. A patch
    /// bounded by cuts is wholly inside or wholly outside, so each is asked once, at its largest
    /// piece.
    fn classify(&self, pieces: &[([u32; 3], Turns)]) -> Vec<bool> {
        let owner = |w: &Turns| match w {
            [_, 0] => Some(0usize),
            [0, _] => Some(1),
            _ => None,
        };
        let mut at_edge: HashMap<[u32; 2], Vec<u32>> = HashMap::new();
        for (n, (v, _)) in pieces.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = (v[k], v[(k + 1) % 3]);
                at_edge.entry([a.min(b), a.max(b)]).or_default().push(n as u32);
            }
        }
        let mut patches = Groups::new(pieces.len());
        for around in at_edge.values() {
            let first = owner(&pieces[around[0] as usize].1);
            if first.is_some() && around.iter().all(|n| owner(&pieces[*n as usize].1) == first) {
                for n in &around[1..] {
                    patches.join(around[0], *n);
                }
            }
        }
        let corners = |v: &[u32; 3]| v.map(|i| self.points.at[i as usize]);
        let area = |v: &[u32; 3]| {
            let [a, b, c] = corners(v);
            (b - a).cross(c - a).length_squared()
        };
        let mut largest: HashMap<u32, (f64, usize)> = HashMap::new();
        let roots: Vec<u32> = (0..pieces.len() as u32).map(|n| patches.root(n)).collect();
        for (n, (v, _)) in pieces.iter().enumerate() {
            let size = area(v);
            let best = largest.entry(roots[n]).or_insert((size, n));
            if size > best.0 {
                *best = (size, n);
            }
        }
        let inside: HashMap<u32, bool> = largest
            .into_iter()
            .filter_map(|(root, (_, n))| {
                let (v, w) = &pieces[n];
                let other = 1 - owner(w)?;
                let [a, b, c] = corners(v);
                let faces = (0..self.faces.len()).filter(|f| self.faces[*f].solid == other).map(|f| self.corners(f));
                Some((root, winding_number((a + b + c) / 3.0, faces) > 0.5))
            })
            .collect();
        roots.iter().map(|root| inside.get(root).copied().unwrap_or(false)).collect()
    }
}

/// Adds the point where an edge passes through a closed triangle, or where an edge lying in its
/// plane enters, leaves or ends within it.
fn edge_meets_triangle(p: DVec3, q: DVec3, [a, b, c]: [DVec3; 3], met: &mut Vec<DVec3>) {
    let (sp, sq) = (orient3d(a, b, c, p), orient3d(a, b, c, q));
    if (sp > 0.0 && sq > 0.0) || (sp < 0.0 && sq < 0.0) {
        return;
    }
    if sp == 0.0 && sq == 0.0 {
        let view = Projection::of((b - a).cross(c - a));
        let flat: [DVec2; 3] = [a, b, c].map(|v| view.apply(v));
        let (fp, fq) = (view.apply(p), view.apply(q));
        met.extend([(p, fp), (q, fq)].iter().filter(|(_, f)| in_triangle(*f, flat)).map(|(v, _)| *v));
        for k in 0..3 {
            if let Some(t) = segment_crossing(fp, fq, flat[k], flat[(k + 1) % 3]) {
                met.push(p.lerp(q, t));
            }
        }
        return;
    }
    let turn = [orient3d(p, q, a, b), orient3d(p, q, b, c), orient3d(p, q, c, a)];
    if turn.iter().all(|s| *s >= 0.0) || turn.iter().all(|s| *s <= 0.0) {
        met.push(if sp == 0.0 {
            p
        } else if sq == 0.0 {
            q
        } else {
            p.lerp(q, sp / (sp - sq))
        });
    }
}

/// Splits a line at every known point on it. The answer depends only on the line, never on the
/// face that asks.
struct Splitter<'a> {
    points: &'a Points,
    by_x: Vec<u32>,
    known: HashMap<[u32; 2], Vec<u32>>,
}

impl<'a> Splitter<'a> {
    fn new(points: &'a Points) -> Self {
        let mut by_x: Vec<u32> = (0..points.at.len() as u32).collect();
        by_x.sort_by(|i, j| points.at[*i as usize].x.total_cmp(&points.at[*j as usize].x).then(i.cmp(j)));
        Self { points, by_x, known: HashMap::new() }
    }

    fn split(&mut self, from: u32, to: u32, mut each: impl FnMut(u32, u32)) {
        let key = [from.min(to), from.max(to)];
        let (points, by_x) = (self.points, &self.by_x);
        let stops = self.known.entry(key).or_insert_with(|| {
            let (a, b) = (points.at[key[0] as usize], points.at[key[1] as usize]);
            let (gap, along) = (points.tolerance, b - a);
            let length = along.length_squared();
            let (low, high) = (a.min(b) - gap, a.max(b) + gap);
            let first = by_x.partition_point(|i| points.at[*i as usize].x < low.x);
            let mut on: Vec<(f64, u32)> = by_x[first..]
                .iter()
                .take_while(|i| points.at[**i as usize].x <= high.x)
                .filter(|i| !key.contains(i))
                .filter_map(|i| {
                    let p = points.at[*i as usize];
                    if !(p.cmpge(low).all() && p.cmple(high).all()) {
                        return None;
                    }
                    let t = (p - a).dot(along) / length;
                    (t > 0.0 && t < 1.0 && p.distance(a + along * t) <= gap).then_some((t, *i))
                })
                .collect();
            on.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
            on.into_iter().map(|(_, i)| i).collect()
        });
        let mut at = from;
        let mut step = |next: u32| {
            each(at, next);
            at = next;
        };
        if from == key[0] {
            stops.iter().for_each(|i| step(*i));
        } else {
            stops.iter().rev().for_each(|i| step(*i));
        }
        step(to);
    }
}
