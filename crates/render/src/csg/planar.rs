//! Triangulates one flat region from its directed outline.
//!
//! Nothing here asks "is this point inside?". Regions are told apart by walking the triangulation
//! and counting the outlines crossed on the way, so a sliver is classified as surely as a big face.

use super::CsgError;
use glam::DVec2;
use spade::handles::FixedVertexHandle;
use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};
use std::collections::{HashMap, VecDeque};

/// How the winding of each of two outlines changes from the right to the left of an edge.
pub(super) type Turns = [i32; 2];

/// The edges a region is cut along, each with its outline direction.
#[derive(Default)]
pub(super) struct Outline {
    /// Keyed low index first.
    turns: HashMap<[u32; 2], Turns>,
    order: Vec<[u32; 2]>,
}

impl Outline {
    /// An edge from `a` to `b`. `turns` is what it adds on its left; opposite edges cancel but stay
    /// as cuts.
    pub(super) fn add(&mut self, a: u32, b: u32, turns: Turns) {
        if a == b {
            return;
        }
        let key = [a.min(b), a.max(b)];
        let sign = if a < b { 1 } else { -1 };
        let slot = self.turns.entry(key).or_insert_with(|| {
            self.order.push(key);
            [0, 0]
        });
        slot[0] += sign * turns[0];
        slot[1] += sign * turns[1];
    }

    /// Counter-clockwise triangles covering everything some outline winds around, each with both
    /// winding numbers. Every edge of the outline is an edge of the result.
    pub(super) fn triangulate(&self, at: impl Fn(u32) -> DVec2) -> Result<Vec<([u32; 3], Turns)>, CsgError> {
        let mut ids: Vec<u32> = self.order.iter().flatten().copied().collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() < 3 {
            return Ok(Vec::new());
        }
        // Spade refuses numbers this close to zero; they are zero.
        let tidy = |x: f64| if x.abs() < 1e-120 { 0.0 } else { x };
        let points: Vec<Point2<f64>> =
            ids.iter().map(|i| at(*i)).map(|p| Point2::new(tidy(p.x), tidy(p.y))).collect();
        let count = points.len();
        let mut cdt = ConstrainedDelaunayTriangulation::<Point2<f64>>::bulk_load_cdt(points, Vec::new())
            .map_err(|_| CsgError::BadNumber)?;
        if cdt.num_vertices() != count {
            return Err(CsgError::Unresolved);
        }
        let handle = |id: u32| FixedVertexHandle::from_index(ids.binary_search(&id).unwrap_or(0));
        for [a, b] in &self.order {
            let (a, b) = (handle(*a), handle(*b));
            if !cdt.can_add_constraint(a, b) {
                return Err(CsgError::Unresolved);
            }
            cdt.add_constraint(a, b);
            // A third point exactly on the edge would have split it.
            if !cdt.exists_constraint(a, b) {
                return Err(CsgError::Unresolved);
            }
        }

        let mut winding: Vec<Option<Turns>> = vec![None; cdt.num_all_faces()];
        winding[cdt.outer_face().fix().index()] = Some([0, 0]);
        let mut queue = VecDeque::new();
        // Seed from the hull, whose far side is the outer face.
        for edge in cdt.convex_hull() {
            queue.push_back(edge.rev().fix());
        }
        while let Some(edge) = queue.pop_front() {
            let edge = cdt.directed_edge(edge);
            let (left, right) = (edge.face().fix().index(), edge.rev().face().fix().index());
            let Some(from) = winding[right].filter(|_| winding[left].is_none()) else { continue };
            let (a, b) = (ids[edge.from().fix().index()], ids[edge.to().fix().index()]);
            let turn = self.turns.get(&[a.min(b), a.max(b)]).copied().unwrap_or([0, 0]);
            let sign = if a < b { 1 } else { -1 };
            winding[left] = Some([from[0] + sign * turn[0], from[1] + sign * turn[1]]);
            // The neighbours across the other two edges see this face on their right.
            for side in [edge.next(), edge.prev()] {
                queue.push_back(side.rev().fix());
            }
        }

        let mut out = Vec::new();
        for face in cdt.inner_faces() {
            let w = winding[face.fix().index()].ok_or(CsgError::Unresolved)?;
            if w != [0, 0] {
                out.push((face.vertices().map(|v| ids[v.fix().index()]), w));
            }
        }
        Ok(out)
    }
}
