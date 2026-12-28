//! Volume and surface area of a closed mesh.

use super::Mesh;
use glam::DVec3;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MeshMeasure {
    pub volume: f64,
    pub surface_area: f64,
}

impl MeshMeasure {
    /// `(volume, area)` with their units, e.g. `("6.43 cm³", "22.1 cm²")`.
    pub fn labels(&self, unit: &str) -> (String, String) {
        let show = |value: f64, power: &str| {
            let digits = if value == 0.0 { 0 } else { (2 - value.abs().log10().floor() as i32).clamp(0, 6) };
            let text = format!("{value:.0$}", digits as usize);
            if unit.is_empty() { text } else { format!("{text} {unit}{power}") }
        };
        (show(self.volume, "³"), show(self.surface_area, "²"))
    }
}

/// Exact for the mesh as given: a sixth of the summed signed tetrahedra, and half the summed cross
/// products. The tetrahedra share a corner of the mesh, so distance from the origin costs nothing.
pub fn measure_mesh(mesh: &Mesh) -> MeshMeasure {
    let origin = mesh.positions.first().copied().unwrap_or(DVec3::ZERO);
    let mut out = MeshMeasure::default();
    for [a, b, c] in mesh.corners() {
        out.volume += (a - origin).dot((b - origin).cross(c - origin)) / 6.0;
        out.surface_area += (b - a).cross(c - a).length() / 2.0;
    }
    out
}
