//! Combining distance fields, with hard edges or melted ones.

use super::Primitive;
use glam::{DAffine3, DVec3};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    Union,
    Subtract,
    Intersect,
}

pub fn union(a: f64, b: f64) -> f64 {
    a.min(b)
}

pub fn subtract(a: f64, b: f64) -> f64 {
    a.max(-b)
}

pub fn intersect(a: f64, b: f64) -> f64 {
    a.max(b)
}

/// Polynomial smooth minimum: within `k` of each other the two surfaces run together, bulging by
/// at most `k / 4`. At `k = 0` it is the plain minimum.
pub fn smooth_union(a: f64, b: f64, k: f64) -> f64 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k / 4.0
}

pub fn smooth_subtract(a: f64, b: f64, k: f64) -> f64 {
    -smooth_union(-a, b, k)
}

pub fn smooth_intersect(a: f64, b: f64, k: f64) -> f64 {
    -smooth_union(-a, -b, k)
}

/// A solid built from primitives.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    /// `to_local` takes a point of the scene into the primitive's own space, without scaling.
    Shape { shape: Primitive, to_local: DAffine3 },
    /// Everything with `normal . p <= offset`.
    Below { normal: DVec3, offset: f64 },
    /// The first part combined with each of the rest in turn. `k` is how far the seams melt.
    Blend { how: Blend, k: f64, parts: Vec<Field> },
}

impl Field {
    pub fn shape(shape: Primitive, place: &DAffine3) -> Self {
        Self::Shape { shape, to_local: place.inverse() }
    }

    pub fn distance(&self, p: DVec3) -> f64 {
        match self {
            Self::Shape { shape, to_local } => shape.distance(to_local.transform_point3(p)),
            Self::Below { normal, offset } => normal.dot(p) - offset,
            Self::Blend { how, k, parts } => {
                let mut each = parts.iter().map(|part| part.distance(p));
                let first = each.next().unwrap_or(f64::MAX);
                each.fold(first, |a, b| match how {
                    Blend::Union => smooth_union(a, b, *k),
                    Blend::Subtract => smooth_subtract(a, b, *k),
                    Blend::Intersect => smooth_intersect(a, b, *k),
                })
            }
        }
    }

    /// The direction the distance grows fastest, by central differences; zero where it has none.
    pub fn normal(&self, p: DVec3, step: f64) -> DVec3 {
        let slope = |axis: DVec3| self.distance(p + axis * step) - self.distance(p - axis * step);
        DVec3::new(slope(DVec3::X), slope(DVec3::Y), slope(DVec3::Z)).normalize_or_zero()
    }

    /// A box around the solid; `None` when it has no parts or no end.
    pub fn bounds(&self) -> Option<(DVec3, DVec3)> {
        match self {
            Self::Shape { shape, to_local } => {
                let place = to_local.inverse();
                let m = place.matrix3;
                let half = shape.half_extent();
                let reach = m.x_axis.abs() * half.x + m.y_axis.abs() * half.y + m.z_axis.abs() * half.z;
                Some((place.translation - reach, place.translation + reach))
            }
            Self::Below { .. } => None,
            Self::Blend { how, k, parts } => {
                let mut boxes = parts.iter().map(Self::bounds);
                let first = boxes.next()?;
                match how {
                    // Each seam bulges by up to a quarter of `k`.
                    Blend::Union => boxes.try_fold(first?, |(lo, hi), b| {
                        let (l, h) = b?;
                        Some((lo.min(l) - k / 4.0, hi.max(h) + k / 4.0))
                    }),
                    Blend::Subtract => first,
                    Blend::Intersect => boxes.flatten().fold(first, |acc, (l, h)| {
                        Some(acc.map_or((l, h), |(lo, hi)| (lo.max(l), hi.min(h))))
                    }),
                }
            }
        }
    }
}
