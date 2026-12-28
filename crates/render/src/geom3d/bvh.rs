//! A bounding-volume tree over triangles, for fast line-of-sight questions.

use glam::Vec3;

use super::mesh::{Aabb, Mesh};

const LEAF: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    /// Distance along the ray, in lengths of its direction.
    pub t: f32,
    /// Which mesh of the set was hit.
    pub part: usize,
}

struct Triangle {
    at: [Vec3; 3],
    part: usize,
}

struct Node {
    bounds: Aabb,
    /// Leaf: first triangle. Branch: right child (the left one is next in the list).
    link: usize,
    /// Triangles in a leaf; 0 marks a branch.
    count: usize,
}

pub struct Bvh {
    nodes: Vec<Node>,
    triangles: Vec<Triangle>,
}

impl Bvh {
    pub fn new<'a>(meshes: impl IntoIterator<Item = &'a Mesh>) -> Self {
        let triangles = meshes
            .into_iter()
            .enumerate()
            .flat_map(|(part, mesh)| mesh.triangles().map(move |at| Triangle { at, part }))
            .collect();
        let mut tree = Self { nodes: Vec::new(), triangles };
        if !tree.triangles.is_empty() {
            tree.split(0, tree.triangles.len());
        }
        tree
    }

    fn split(&mut self, from: usize, to: usize) {
        let mut bounds = Aabb::EMPTY;
        let mut centers = Aabb::EMPTY;
        for t in &self.triangles[from..to] {
            t.at.iter().for_each(|p| bounds.grow(*p));
            centers.grow(centroid(&t.at));
        }
        let me = self.nodes.len();
        self.nodes.push(Node { bounds, link: from, count: to - from });
        if to - from <= LEAF {
            return;
        }
        let size = centers.size();
        let axis = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
        let mid = (to - from) / 2;
        self.triangles[from..to]
            .select_nth_unstable_by(mid, |a, b| centroid(&a.at)[axis].total_cmp(&centroid(&b.at)[axis]));
        self.split(from, from + mid);
        let right = self.nodes.len();
        self.split(from + mid, to);
        self.nodes[me].link = right;
        self.nodes[me].count = 0;
    }

    /// Calls `on_hit` for each crossing with `min < t < max`, until it returns the new `max`.
    fn walk(&self, origin: Vec3, dir: Vec3, min: f32, mut max: f32, mut on_hit: impl FnMut(Hit) -> f32) {
        let inverse = dir.recip();
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let Some(node) = self.nodes.get(at) else { continue };
            if !crosses(&node.bounds, origin, inverse, min, max) {
                continue;
            }
            if node.count == 0 {
                stack.push(node.link);
                stack.push(at + 1);
                continue;
            }
            for t in &self.triangles[node.link..node.link + node.count] {
                if let Some(d) = intersect(&t.at, origin, dir).filter(|d| *d > min && *d < max) {
                    max = on_hit(Hit { t: d, part: t.part });
                }
            }
        }
    }

    /// The nearest crossing that `counts`.
    pub fn first(&self, origin: Vec3, dir: Vec3, max: f32, counts: impl Fn(&Hit) -> bool) -> Option<Hit> {
        let mut best: Option<Hit> = None;
        self.walk(origin, dir, 0.0, max, |hit| {
            if counts(&hit) && best.is_none_or(|b| hit.t < b.t) {
                best = Some(hit);
            }
            best.map_or(max, |b| b.t)
        });
        best
    }

    /// Whether anything that `counts` stands between two points. Their own surfaces do not.
    pub fn blocked(&self, from: Vec3, to: Vec3, counts: impl Fn(&Hit) -> bool) -> bool {
        let mut found = false;
        self.walk(from, to - from, 1e-4, 1.0 - 1e-3, |hit| {
            found |= counts(&hit);
            if found { f32::NEG_INFINITY } else { 1.0 - 1e-3 }
        });
        found
    }

    /// Whether a point is in the material, not outside it nor in a cavity.
    pub fn encloses(&self, p: Vec3) -> bool {
        // Off every axis, so the ray does not run along a face or an edge.
        let dir = Vec3::new(0.5377, 0.7213, 0.4361);
        let mut crossings = 0;
        self.walk(p, dir, 0.0, f32::INFINITY, |_| {
            crossings += 1;
            f32::INFINITY
        });
        crossings % 2 == 1
    }
}

pub(crate) fn centroid(t: &[Vec3; 3]) -> Vec3 {
    (t[0] + t[1] + t[2]) / 3.0
}

fn crosses(b: &Aabb, origin: Vec3, inverse: Vec3, min: f32, max: f32) -> bool {
    let (near, far) = ((b.min - origin) * inverse, (b.max - origin) * inverse);
    let (enter, leave) = (near.min(far).max_element().max(min), near.max(far).min_element().min(max));
    enter <= leave
}

/// Möller–Trumbore, both faces.
fn intersect(t: &[Vec3; 3], origin: Vec3, dir: Vec3) -> Option<f32> {
    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let s = (origin - t[0]) / det;
    let u = s.dot(p);
    let q = s.cross(e1);
    let v = dir.dot(q);
    (u >= 0.0 && v >= 0.0 && u + v <= 1.0).then(|| e2.dot(q))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    #[test]
    fn rays_agree_with_testing_every_triangle() {
        let meshes = [
            Mesh::torus(1.0, 0.3, 24),
            Mesh::cuboid(Vec3::splat(0.7)).moved(Quat::from_rotation_y(0.4), Vec3::new(1.5, 0.2, 0.0)),
            Mesh::ellipsoid(Vec3::splat(0.4), 16),
        ];
        let tree = Bvh::new(&meshes);
        let mut hits = 0;
        for i in 0..400 {
            let a = i as f32;
            let origin = Vec3::new((a * 0.7).sin() * 4.0, (a * 1.3).cos() * 3.0, (a * 0.37).cos() * 4.0);
            let dir = Vec3::new((a * 2.1).sin(), 0.3 * (a * 0.9).sin(), (a * 1.7).cos()) - origin;
            let brute = meshes
                .iter()
                .flat_map(Mesh::triangles)
                .filter_map(|t| intersect(&t, origin, dir))
                .filter(|t| *t > 0.0)
                .fold(f32::INFINITY, f32::min);
            let found = tree.first(origin, dir, f32::INFINITY, |_| true).map_or(f32::INFINITY, |h| h.t);
            assert_eq!(found, brute, "ray {i}");
            hits += usize::from(brute.is_finite());
        }
        assert!(hits > 100, "the rays mostly hit something: {hits}");
        assert!(tree.encloses(Vec3::new(1.5, 0.2, 0.0)) && !tree.encloses(Vec3::new(0.0, 3.0, 0.0)));
        assert!(!Bvh::new(&[]).blocked(Vec3::ZERO, Vec3::X, |_| true));
    }
}
