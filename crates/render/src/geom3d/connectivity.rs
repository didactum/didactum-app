//! The one-body check: in a real assembly every part touches another.

use glam::Vec3;

use super::bvh::{centroid, Bvh};
use super::mesh::{Aabb, Mesh};

/// A part, or a clump of them, that nothing holds.
#[derive(Debug, Clone, PartialEq)]
pub struct DisconnectedPart {
    pub part: String,
    /// The closest part of the main body.
    pub nearest: String,
    pub gap: f32,
    /// One line that says how to join it.
    pub fix: String,
}

pub struct Body<'a> {
    pub id: &'a str,
    pub mesh: &'a Mesh,
    /// Meant to hang free: a satellite, an orbital, an exploded view.
    pub floating: bool,
}

/// Every part that touches nothing connected to the main body, the largest joined group.
/// `slack` is the gap still counted as touching.
pub fn disconnected(bodies: &[Body<'_>], slack: f32) -> Vec<DisconnectedPart> {
    let bounds: Vec<Aabb> = bodies.iter().map(|b| b.mesh.bounds()).collect();
    let trees: Vec<Bvh> = bodies.iter().map(|b| Bvh::new([b.mesh])).collect();
    let mut group: Vec<usize> = (0..bodies.len()).collect();
    for a in 0..bodies.len() {
        for b in a + 1..bodies.len() {
            if group[a] != group[b]
                && bounds[a].touches(&bounds[b], slack)
                && (reaches(bodies[a].mesh, &trees[b], slack) || reaches(bodies[b].mesh, &trees[a], slack))
            {
                let (from, to) = (group[b], group[a]);
                group.iter_mut().filter(|g| **g == from).for_each(|g| *g = to);
            }
        }
    }
    // The body is the group with the most parts, then the biggest one.
    let weight = |g: usize| {
        let members: Vec<usize> = (0..bodies.len()).filter(|i| group[*i] == g).collect();
        let anchored = members.iter().filter(|i| !bodies[**i].floating).count();
        (anchored, members.iter().map(|i| bounds[*i].radius()).fold(0.0, f32::max))
    };
    let Some(main) = group.iter().copied().max_by(|a, b| {
        let (a, b) = (weight(*a), weight(*b));
        a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
    }) else {
        return Vec::new();
    };
    (0..bodies.len())
        .filter(|i| group[*i] != main && !bodies[*i].floating)
        .filter_map(|i| {
            // Exact distances only for the few whose boxes are closest.
            let apart = |j: &usize| {
                let (a, b) = (&bounds[i], &bounds[*j]);
                (b.min - a.max).max(a.min - b.max).max(Vec3::ZERO).length()
            };
            let mut held: Vec<usize> = (0..bodies.len()).filter(|j| group[*j] == main).collect();
            held.sort_by(|a, b| apart(a).total_cmp(&apart(b)));
            let (nearest, from, to) = held
                .into_iter()
                .take(3)
                .map(|j| {
                    let (from, to) = closest(bodies[i].mesh, bodies[j].mesh);
                    (j, from, to)
                })
                .min_by(|a, b| a.1.distance(a.2).total_cmp(&b.1.distance(b.2)))?;
            let (id, other, step) = (bodies[i].id, bodies[nearest].id, to - from);
            Some(DisconnectedPart {
                part: id.to_string(),
                nearest: other.to_string(),
                gap: step.length(),
                fix: format!(
                    "fix: move \"{id}\" by {:.2},{:.2},{:.2} so it meets \"{other}\", or add floating:true if it hangs free.",
                    step.x, step.y, step.z
                ),
            })
        })
        .collect()
}

/// Whether `mesh` crosses, touches or is buried in the solid behind `tree`.
fn reaches(mesh: &Mesh, tree: &Bvh, slack: f32) -> bool {
    let near = |p: Vec3, n: Vec3| tree.first(p - n * slack, n, slack * 2.0, |_| true).is_some();
    mesh.triangles().any(|t| {
        let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
        n != Vec3::ZERO
            && (near(centroid(&t), n)
                || (0..3).any(|k| {
                    near(t[k], n) || tree.first(t[k], t[(k + 1) % 3] - t[k], 1.0, |_| true).is_some()
                }))
    }) || mesh.positions.first().is_some_and(|p| tree.encloses(*p))
}

/// The closest corner of `a` and the point of `b` nearest to it.
fn closest(a: &Mesh, b: &Mesh) -> (Vec3, Vec3) {
    let mut best = (Vec3::ZERO, Vec3::INFINITY);
    let mut least = f32::INFINITY;
    for t in b.triangles() {
        for p in &a.positions {
            let q = on_triangle(*p, &t);
            let d = p.distance_squared(q);
            if d < least {
                (least, best) = (d, (*p, q));
            }
        }
    }
    best
}

/// The point of a triangle nearest to `p` (Ericson, Real-Time Collision Detection 5.1.5).
fn on_triangle(p: Vec3, &[a, b, c]: &[Vec3; 3]) -> Vec3 {
    let (ab, ac) = (b - a, c - a);
    let (d1, d2) = (ab.dot(p - a), ac.dot(p - a));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let (d3, d4) = (ab.dot(p - b), ac.dot(p - b));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return a + ab * (d1 / (d1 - d3));
    }
    let (d5, d6) = (ab.dot(p - c), ac.dot(p - c));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return a + ac * (d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 >= d3 && d5 >= d6 {
        return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let sum = va + vb + vc;
    if sum.abs() < 1e-20 { a } else { a + ab * (vb / sum) + ac * (vc / sum) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    fn at(mesh: Mesh, x: f32, y: f32, z: f32) -> Mesh {
        mesh.moved(Quat::IDENTITY, Vec3::new(x, y, z))
    }

    fn check(parts: &[(&str, Mesh)]) -> Vec<DisconnectedPart> {
        let bodies: Vec<Body<'_>> = parts.iter().map(|(id, mesh)| Body { id, mesh, floating: *id == "moon" }).collect();
        disconnected(&bodies, 0.01)
    }

    #[test]
    fn a_loose_part_is_named_with_the_move_that_joins_it() {
        let base = || ("base", Mesh::cuboid(Vec3::new(2.0, 0.2, 2.0)));
        let post = |y: f32| ("post", at(Mesh::cylinder(0.2, 1.0, 16), 0.0, y, 0.0));
        let knob = || ("knob", at(Mesh::ellipsoid(Vec3::splat(0.3), 12), 0.0, 1.2, 0.0));
        // Standing on the base, face to face, and pushed into it, are both joined.
        assert_eq!(check(&[base(), post(0.6), knob()]), []);
        assert_eq!(check(&[base(), post(0.5), knob()]), []);

        let apart = check(&[base(), post(0.6), ("cap", at(Mesh::cuboid(Vec3::splat(0.2)), 0.0, 1.6, 0.0))]);
        assert_eq!(apart.len(), 1);
        assert_eq!((apart[0].part.as_str(), apart[0].nearest.as_str()), ("cap", "post"));
        assert!((apart[0].gap - 0.4).abs() < 1e-3, "{apart:?}");
        assert!(apart[0].fix.starts_with("fix: move \"cap\" by ") && apart[0].fix.contains("-0.40"), "{}", apart[0].fix);

        assert_eq!(check(&[base(), ("moon", at(Mesh::ellipsoid(Vec3::ONE, 12), 5.0, 0.0, 0.0))]), []);
    }

    #[test]
    fn overlapping_boxes_are_not_contact_and_a_cavity_is_not_material() {
        // The ball is inside the ring's bounds, in the hole.
        let ring = Mesh::torus(1.0, 0.2, 24);
        let ball = || ("ball", Mesh::ellipsoid(Vec3::splat(0.3), 12));
        assert_eq!(check(&[("ring", ring), ball()]).len(), 1);
        let shell = Mesh::cuboid(Vec3::splat(2.0)).merged(&Mesh::cuboid(Vec3::splat(1.8)).inverted());
        assert_eq!(check(&[("shell", shell), ball()]).len(), 1, "loose in an empty box");
        assert_eq!(check(&[("rock", Mesh::cuboid(Vec3::splat(2.0))), ball()]), [], "set in solid rock");
    }
}
