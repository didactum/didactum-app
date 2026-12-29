//! Exact geometric predicates. Every yes/no question about which side a point is on is answered by
//! Shewchuk's adaptive arithmetic (`robust`), so the sign is right even for grazing contact.

use glam::{DVec2, DVec3};
use robust::{Coord, Coord3D};

fn c3(p: DVec3) -> Coord3D<f64> {
    Coord3D { x: p.x, y: p.y, z: p.z }
}

/// Positive when `d` is on the side the normal of `a, b, c` (counter-clockwise) points to, negative
/// behind it, and exactly zero when the four points are coplanar.
pub fn orient3d(a: DVec3, b: DVec3, c: DVec3, d: DVec3) -> f64 {
    -robust::orient3d(c3(a), c3(b), c3(c), c3(d))
}

/// Positive when `c` is left of the line from `a` to `b`, zero when the three are collinear.
pub fn orient2d(a: DVec2, b: DVec2, c: DVec2) -> f64 {
    robust::orient2d(
        Coord { x: a.x, y: a.y },
        Coord { x: b.x, y: b.y },
        Coord { x: c.x, y: c.y },
    )
}

/// The parameter along `p -> q` where two segments properly cross, if they do. Touching is not
/// crossing.
pub fn segment_crossing(p: DVec2, q: DVec2, a: DVec2, b: DVec2) -> Option<f64> {
    let (sp, sq) = (orient2d(a, b, p), orient2d(a, b, q));
    let (sa, sb) = (orient2d(p, q, a), orient2d(p, q, b));
    let opposite = |x: f64, y: f64| (x > 0.0 && y < 0.0) || (x < 0.0 && y > 0.0);
    (opposite(sp, sq) && opposite(sa, sb)).then_some(sp / (sp - sq))
}

/// Whether `p` is in the closed triangle, whichever way it winds.
pub fn in_triangle(p: DVec2, [a, b, c]: [DVec2; 3]) -> bool {
    let s = [orient2d(a, b, p), orient2d(b, c, p), orient2d(c, a, p)];
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

/// Which two coordinates to keep when a plane is looked at along its dominant axis. Keeping
/// coordinates instead of rotating them makes the projection exact, and the order keeps
/// counter-clockwise counter-clockwise as seen from the positive axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    AlongX,
    AlongY,
    AlongZ,
}

impl Projection {
    pub fn of(normal: DVec3) -> Self {
        let n = normal.abs();
        if n.x >= n.y && n.x >= n.z {
            Self::AlongX
        } else if n.y >= n.z {
            Self::AlongY
        } else {
            Self::AlongZ
        }
    }

    pub fn apply(self, p: DVec3) -> DVec2 {
        match self {
            Self::AlongX => DVec2::new(p.y, p.z),
            Self::AlongY => DVec2::new(p.z, p.x),
            Self::AlongZ => DVec2::new(p.x, p.y),
        }
    }
}

/// How many times the triangles wrap around `p`: 1 inside a closed outward-facing surface, 0
/// outside (van Oosterom and Strackee's solid angle, summed).
pub fn winding_number(p: DVec3, triangles: impl Iterator<Item = [DVec3; 3]>) -> f64 {
    let mut total = 0.0;
    for [a, b, c] in triangles {
        let (a, b, c) = (a - p, b - p, c - p);
        let (la, lb, lc) = (a.length(), b.length(), c.length());
        let det = a.dot(b.cross(c));
        let den = la * lb * lc + a.dot(b) * lc + b.dot(c) * la + c.dot(a) * lb;
        if det != 0.0 || den != 0.0 {
            total += 2.0 * det.atan2(den);
        }
    }
    total / (4.0 * std::f64::consts::PI)
}
