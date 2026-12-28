//! Ambient occlusion read from the distance field: how much open sky a point of the surface sees.

use super::Field;
use glam::DVec3;

/// The darkest a crease gets.
pub const AO_FLOOR: f64 = 0.15;

/// Marches a bundle of cones away from the surface, one along the normal and five leaning out. A
/// cone is blocked by as much as the nearest surface intrudes on it. Returns `AO_FLOOR..=1`, 1 for
/// a point that sees nothing but sky. `reach` is how far away a surface can still cast shade.
pub fn ambient_occlusion(field: &Field, p: DVec3, normal: DVec3, reach: f64) -> f64 {
    const STEPS: usize = 5;
    const LEAN: f64 = 0.7;
    // Nothing is near enough to shade it.
    if reach.is_nan() || reach <= 0.0 {
        return 1.0;
    }
    let u = normal.any_orthonormal_vector();
    let v = normal.cross(u);
    let cone = |dir: DVec3| {
        // Over open flat ground a leaning cone is this far from the surface per unit travelled.
        let open = dir.dot(normal);
        let (mut blocked, mut weight) = (0.0, 0.0);
        for step in 1..=STEPS {
            let along = reach * step as f64 / STEPS as f64;
            let expected = along * open;
            let w = 1.0 / step as f64;
            blocked += w * ((expected - field.distance(p + dir * along)) / expected).clamp(0.0, 1.0);
            weight += w;
        }
        blocked / weight
    };
    let mut shade = cone(normal) * 0.3;
    for i in 0..5 {
        let (s, c) = (std::f64::consts::TAU * f64::from(i) / 5.0).sin_cos();
        shade += 0.14 * cone((normal * (1.0 - LEAN * LEAN).sqrt() + (u * c + v * s) * LEAN).normalize());
    }
    (1.0 - 1.4 * shade).clamp(AO_FLOOR, 1.0)
}
