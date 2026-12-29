//! Signed distance to simple solids: negative inside, zero on the surface. Each is centred on the
//! origin, and those with an axis run along z.

use glam::{DVec2, DVec3, Vec3Swizzles};
use std::f64::consts::{PI, TAU};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Primitive {
    Sphere { radius: f64 },
    /// `size` includes the rounding.
    RoundedBox { size: DVec3, round: f64 },
    /// `height` is tip to tip.
    Capsule { radius: f64, height: f64 },
    Cylinder { radius: f64, height: f64 },
    /// `major` to the middle of the tube, `minor` the tube itself.
    Torus { major: f64, minor: f64 },
    Ellipsoid { radii: DVec3 },
    Cone { bottom: f64, top: f64, height: f64 },
    /// A regular prism with corners at distance `radius` from the axis.
    Prism { sides: u32, radius: f64, height: f64 },
}

impl Primitive {
    pub fn distance(&self, p: DVec3) -> f64 {
        match *self {
            Self::Sphere { radius } => p.length() - radius,
            Self::RoundedBox { size, round } => {
                let round = round.clamp(0.0, size.min_element() / 2.0);
                outside(p.abs() - (size / 2.0 - round)) - round
            }
            Self::Capsule { radius, height } => {
                let half = (height / 2.0 - radius).max(0.0);
                (p - DVec3::Z * p.z.clamp(-half, half)).length() - radius
            }
            Self::Cylinder { radius, height } => {
                extruded(p.xy().length() - radius, p.z.abs() - height / 2.0)
            }
            Self::Torus { major, minor } => DVec2::new(p.xy().length() - major, p.z).length() - minor,
            // First-order: exact on the surface and along the axes, close enough between them to
            // march and mesh.
            Self::Ellipsoid { radii } => {
                let (k0, k1) = ((p / radii).length(), (p / (radii * radii)).length());
                if k1 <= f64::MIN_POSITIVE { -radii.min_element() } else { k0 * (k0 - 1.0) / k1 }
            }
            Self::Cone { bottom, top, height } => {
                let (q, h) = (DVec2::new(p.xy().length(), p.z), height / 2.0);
                let rim = if q.y < 0.0 { bottom } else { top };
                let end = DVec2::new(q.x - q.x.min(rim), q.y.abs() - h);
                let (tip, slope) = (DVec2::new(top, h), DVec2::new(top - bottom, 2.0 * h));
                let side = q - tip + slope * ((tip - q).dot(slope) / slope.length_squared()).clamp(0.0, 1.0);
                let sign = if side.x < 0.0 && end.y < 0.0 { -1.0 } else { 1.0 };
                sign * end.length_squared().min(side.length_squared()).sqrt()
            }
            Self::Prism { sides, radius, height } => {
                let sector = TAU / f64::from(sides.max(3));
                let turn = p.y.atan2(p.x).rem_euclid(sector) - sector / 2.0;
                let (across, r) = (p.xy().length(), radius * (sector / 2.0).cos());
                let q = DVec2::new(across * turn.cos() - r, across * turn.sin());
                let half_side = radius * (PI / f64::from(sides.max(3))).sin();
                let flat = if q.x <= 0.0 { q.x } else { DVec2::new(q.x, (q.y.abs() - half_side).max(0.0)).length() };
                extruded(flat, p.z.abs() - height / 2.0)
            }
        }
    }

    /// Half the size of the box around it.
    pub fn half_extent(&self) -> DVec3 {
        match *self {
            Self::Sphere { radius } => DVec3::splat(radius),
            Self::RoundedBox { size, .. } => size / 2.0,
            Self::Capsule { radius, height } => DVec3::new(radius, radius, (height / 2.0).max(radius)),
            Self::Cylinder { radius, height } | Self::Prism { radius, height, .. } => {
                DVec3::new(radius, radius, height / 2.0)
            }
            Self::Torus { major, minor } => DVec3::new(major + minor, major + minor, minor),
            Self::Ellipsoid { radii } => radii,
            Self::Cone { bottom, top, height } => DVec3::new(bottom.max(top), bottom.max(top), height / 2.0),
        }
    }
}

/// Distance to a box corner given the distances past each of its faces.
fn outside(q: DVec3) -> f64 {
    q.max(DVec3::ZERO).length() + q.max_element().min(0.0)
}

/// A flat outline pulled along z.
fn extruded(outline: f64, end: f64) -> f64 {
    DVec2::new(outline.max(0.0), end.max(0.0)).length() + outline.max(end).min(0.0)
}
