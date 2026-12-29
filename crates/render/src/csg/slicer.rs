//! Cuts a closed solid with a plane and closes the cut with a solid face.

use super::mesh::Mesh;
use super::planar::Outline;
use super::{CsgError, MAX_TRIANGLES};
use glam::{DVec2, DVec3};
use std::collections::HashMap;

/// A solid made ready to be cut at any offset along one direction. Preparing measures every vertex
/// along that direction once and sorts the faces by where they begin, so moving the plane only
/// touches the faces it reaches.
#[derive(Debug, Clone)]
pub struct PreparedPlaneSlicer {
    mesh: Mesh,
    normal: DVec3,
    /// In-plane axes, with `u x v = normal`.
    u: DVec3,
    v: DVec3,
    heights: Vec<f64>,
    /// `(lowest, highest, face)`, lowest first.
    spans: Vec<(f64, f64, u32)>,
    /// Vertices this close to the plane are on it.
    flat: f64,
}

/// The part of a solid with `normal . p <= offset`, closed by its cross-section.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SlicedSolid {
    /// Closed: the surface that was kept, then the cut face.
    pub solid: Mesh,
    /// Triangles from here on are the cut face.
    pub cap_start: usize,
    pub cap_area: f64,
}

impl SlicedSolid {
    /// The kept surface without the cut face.
    pub fn body(&self) -> Mesh {
        self.part(&self.solid.triangles[..self.cap_start])
    }

    /// Only the cut face.
    pub fn cap_part(&self) -> Mesh {
        self.part(&self.solid.triangles[self.cap_start..])
    }

    fn part(&self, triangles: &[[u32; 3]]) -> Mesh {
        Mesh { positions: self.solid.positions.clone(), triangles: triangles.to_vec() }.compacted()
    }
}

/// The volume below a plane and the area of the cut.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SliceMeasure {
    pub volume: f64,
    pub cap_area: f64,
}

impl PreparedPlaneSlicer {
    pub fn new(mesh: &Mesh, normal: DVec3) -> Result<Self, CsgError> {
        let normal = normal.try_normalize().ok_or(CsgError::NoDirection)?;
        if mesh.positions.iter().any(|p| !p.is_finite()) {
            return Err(CsgError::BadNumber);
        }
        if mesh.triangles.len() > MAX_TRIANGLES {
            return Err(CsgError::TooDetailed(mesh.triangles.len()));
        }
        if !mesh.is_empty() && !mesh.is_watertight_manifold() {
            return Err(CsgError::NotClosed);
        }
        // Parts that only touch share the vertices there while the cut is traced.
        let mesh = mesh.welded();
        let heights: Vec<f64> = mesh.positions.iter().map(|p| normal.dot(*p)).collect();
        let mut spans: Vec<(f64, f64, u32)> = mesh
            .triangles
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let h = t.map(|v| heights[v as usize]);
                (h[0].min(h[1]).min(h[2]), h[0].max(h[1]).max(h[2]), i as u32)
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        let reach = mesh.positions.iter().map(|p| p.abs().max_element()).fold(0.0, f64::max);
        let u = normal.any_orthonormal_vector();
        Ok(Self { mesh, normal, u, v: normal.cross(u), heights, spans, flat: reach * 1e-9 })
    }

    pub fn normal(&self) -> DVec3 {
        self.normal
    }

    /// The least and greatest offset at which the plane touches the solid.
    pub fn range(&self) -> (f64, f64) {
        let low = self.spans.first().map_or(0.0, |s| s.0);
        (low, self.spans.iter().map(|s| s.1).fold(low, f64::max))
    }

    /// Cuts at `offset`. Below the solid nothing is left; above it nothing is cut.
    pub fn slice(&self, offset: f64) -> Result<SlicedSolid, CsgError> {
        if !offset.is_finite() {
            return Err(CsgError::BadNumber);
        }
        // Two corners of a cut can only coincide where the solid pinches to a point exactly at the
        // plane. The section just below is the same picture.
        (0..4)
            .find_map(|n| self.slice_at(offset - f64::from(n) * 64.0 * self.flat).ok())
            .ok_or(CsgError::Unresolved)
    }

    fn slice_at(&self, offset: f64) -> Result<SlicedSolid, CsgError> {
        let mut solid = Mesh { positions: self.mesh.positions.clone(), triangles: Vec::new() };
        let mut new_vertex: HashMap<[u32; 2], u32> = HashMap::new();
        let mut section = Outline::default();
        for (_, high, face) in self.spans.iter().take_while(|s| s.0 < offset - self.flat) {
            let t = self.mesh.triangles[*face as usize];
            if *high < offset - self.flat {
                solid.triangles.push(t);
                continue;
            }
            let (corners, n, edge) = self.clip(t, offset, |a, b, p| {
                *new_vertex.entry([a.min(b), a.max(b)]).or_insert_with(|| {
                    solid.positions.push(p);
                    solid.positions.len() as u32 - 1
                })
            });
            for k in 1..n.saturating_sub(1) {
                solid.push_face([corners[0], corners[k], corners[k + 1]]);
            }
            if let Some([leaves, enters]) = edge {
                section.add(enters, leaves, [1, 0]);
            }
        }
        let cap_start = solid.triangles.len();
        let flat = |i: u32| self.flatten(solid.positions[i as usize]);
        let cap = section.triangulate(flat)?;
        if cap.iter().any(|(_, w)| w[0] != 1) {
            return Err(CsgError::Unresolved);
        }
        let cap_area = cap
            .iter()
            .map(|(t, _)| {
                let [a, b, c] = t.map(flat);
                (b - a).perp_dot(c - a) / 2.0
            })
            .sum();
        solid.triangles.extend(cap.into_iter().map(|(t, _)| t));
        let mut solid = solid.compacted();
        if !solid.is_empty() && !solid.is_watertight_manifold() {
            solid = solid.with_touching_parts_separated();
            if !solid.is_watertight_manifold() {
                return Err(CsgError::Unresolved);
            }
        }
        Ok(SlicedSolid { solid, cap_start, cap_area })
    }

    /// The volume and section at `offset` without building the cut solid: cheap enough for every
    /// step of a slider. Measured from a point on the plane, where the cut face itself adds nothing.
    pub fn measure(&self, offset: f64) -> SliceMeasure {
        let on_plane = self.normal * offset;
        let mut out = SliceMeasure::default();
        let mut placed: Vec<DVec3> = Vec::with_capacity(4);
        for (_, _, face) in self.spans.iter().take_while(|s| s.0 < offset - self.flat) {
            let t = self.mesh.triangles[*face as usize];
            placed.clear();
            let (corners, n, edge) = self.clip(t, offset, |_, _, p| {
                placed.push(p);
                (self.mesh.positions.len() + placed.len() - 1) as u32
            });
            let at = |i: u32| {
                let i = i as usize;
                self.mesh.positions.get(i).copied().unwrap_or_else(|| placed[i - self.mesh.positions.len()])
            };
            for k in 1..n.saturating_sub(1) {
                let [a, b, c] = [corners[0], corners[k], corners[k + 1]].map(|i| at(i) - on_plane);
                out.volume += a.dot(b.cross(c)) / 6.0;
            }
            if let Some([leaves, enters]) = edge {
                out.cap_area += self.flatten(at(enters)).perp_dot(self.flatten(at(leaves))) / 2.0;
            }
        }
        out
    }

    fn flatten(&self, p: DVec3) -> DVec2 {
        DVec2::new(self.u.dot(p), self.v.dot(p))
    }

    /// What is left of a face below the plane: its corners, how many, and the edge along the cut as
    /// `[where the outline leaves, where it comes back]`. A corner on the plane counts as cut away,
    /// so a face lying in the plane is replaced by the cut face and never doubles it.
    fn clip(
        &self,
        t: [u32; 3],
        offset: f64,
        mut crossing: impl FnMut(u32, u32, DVec3) -> u32,
    ) -> ([u32; 4], usize, Option<[u32; 2]>) {
        let height = |i: u32| self.heights[i as usize] - offset;
        let kept = |i: u32| height(i) < -self.flat;
        let mut cross = |inside: u32, outside: u32| {
            if height(outside) <= self.flat {
                return outside;
            }
            // Always from the lower id, so both faces at an edge get the same bits.
            let (a, b) = (inside.min(outside), inside.max(outside));
            let (pa, pb) = (self.mesh.positions[a as usize], self.mesh.positions[b as usize]);
            crossing(a, b, pa.lerp(pb, height(a) / (height(a) - height(b))))
        };
        let (mut corners, mut n) = ([0u32; 4], 0);
        let (mut leaves, mut enters) = (None, None);
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            if kept(a) {
                corners[n] = a;
                n += 1;
            }
            if kept(a) != kept(b) {
                let x = if kept(a) { cross(a, b) } else { cross(b, a) };
                corners[n] = x;
                n += 1;
                *(if kept(a) { &mut leaves } else { &mut enters }) = Some(x);
            }
        }
        (corners, n, leaves.zip(enters).filter(|(a, b)| a != b).map(|(a, b)| [a, b]))
    }
}
