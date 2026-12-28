//! Meshes a distance field with Surface Nets: a vertex in every grid cell the surface passes
//! through, a quad across every grid edge it crosses.
//!
//! The plain method gives a cell one vertex even when two sheets of surface pass through it, which
//! pinches them together. Here each sheet has its own, so the mesh is closed and manifold whatever
//! the field does.

use super::{Field, SdfError};
use crate::csg::Mesh;
use glam::DVec3;
use std::collections::HashMap;

/// Cells along the longest side.
pub const DEFAULT_RESOLUTION: usize = 28;
/// Past this a shape costs more than it shows.
pub const MAX_RESOLUTION: usize = 48;
const MIN_RESOLUTION: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct ClayMesh {
    pub mesh: Mesh,
    /// The field's own slope at each vertex, so shading ignores the grid.
    pub normals: Vec<DVec3>,
    /// The side of one grid cell.
    pub cell: f64,
}

/// A closed mesh of the field's zero surface. `resolution` is clamped, so the grid never has more
/// than about 150,000 samples.
pub fn extract(field: &Field, resolution: usize) -> Result<ClayMesh, SdfError> {
    let (low, high) = field.bounds().ok_or(SdfError::Empty)?;
    if !low.is_finite() || !high.is_finite() {
        return Err(SdfError::BadNumber);
    }
    let size = high - low;
    if size.min_element() <= 0.0 {
        return Err(SdfError::Empty);
    }
    let resolution = resolution.clamp(MIN_RESOLUTION, MAX_RESOLUTION);
    let cell = size.max_element() / resolution as f64;
    let mesh = Grid::sample(field, low - cell * 1.5, high, cell).net(field);
    if mesh.is_empty() {
        return Err(SdfError::Empty);
    }
    let normals = vertex_normals(field, &mesh, cell);
    Ok(ClayMesh { mesh, normals, cell })
}

type Node = [usize; 3];

/// The corners of each side of a cell, in order around it. Corner `c` is at `x = c & 1`,
/// `y = c >> 1 & 1`, `z = c >> 2`.
const SIDES: [[usize; 4]; 6] =
    [[0, 2, 6, 4], [1, 3, 7, 5], [0, 1, 5, 4], [2, 3, 7, 6], [0, 1, 3, 2], [4, 5, 7, 6]];
/// Slots for a cell's edges, numbered `3 * lower corner + axis`.
const EDGES: usize = 24;

fn edge_between(a: usize, b: usize) -> usize {
    3 * a.min(b) + (a ^ b).trailing_zeros() as usize
}

struct Grid {
    values: Vec<f64>,
    samples: Node,
    origin: DVec3,
    cell: f64,
}

impl Grid {
    fn sample(field: &Field, origin: DVec3, high: DVec3, cell: f64) -> Self {
        let samples = ((high - origin) / cell).ceil().to_array().map(|n| n as usize + 3);
        let mut grid = Self { values: Vec::with_capacity(samples.iter().product()), samples, origin, cell };
        for z in 0..samples[2] {
            for y in 0..samples[1] {
                for x in 0..samples[0] {
                    let d = field.distance(grid.point([x, y, z]));
                    grid.values.push(if d.is_finite() { d } else { cell });
                }
            }
        }
        grid
    }

    fn index(&self, [x, y, z]: Node) -> usize {
        x + self.samples[0] * (y + self.samples[1] * z)
    }

    fn point(&self, n: Node) -> DVec3 {
        self.origin + DVec3::from_array(n.map(|v| v as f64)) * self.cell
    }

    fn inside(&self, n: Node) -> bool {
        self.values[self.index(n)] < 0.0
    }

    /// Where the surface crosses between two neighbouring samples.
    fn crossing(&self, a: Node, b: Node) -> DVec3 {
        let (va, vb) = (self.values[self.index(a)], self.values[self.index(b)]);
        self.point(a).lerp(self.point(b), va / (va - vb))
    }

    fn net(&self, field: &Field) -> Mesh {
        let [nx, ny, nz] = self.samples;
        let mut mesh = Mesh::default();
        let mut slot = vec![u32::MAX; self.values.len()];
        // For each cell the surface enters, the vertex that serves each of its edges.
        let mut served: Vec<[u32; EDGES]> = Vec::new();
        for z in 0..nz - 1 {
            for y in 0..ny - 1 {
                for x in 0..nx - 1 {
                    if let Some(vertices) = self.cell_vertices(field, [x, y, z], &mut mesh) {
                        slot[self.index([x, y, z])] = served.len() as u32;
                        served.push(vertices);
                    }
                }
            }
        }

        // Where two sheets cross one side of a cell, each gets a vertex of its own on that side.
        let mut between: HashMap<(usize, usize), u32> = HashMap::new();
        for z in 1..nz - 1 {
            for y in 1..ny - 1 {
                for x in 1..nx - 1 {
                    let here = [x, y, z];
                    for d in 0..3 {
                        let mut next = here;
                        next[d] += 1;
                        let inside = self.inside(here);
                        if inside == self.inside(next) {
                            continue;
                        }
                        // The four cells around this edge, counter-clockwise about it.
                        let (e, f) = ((d + 1) % 3, (d + 2) % 3);
                        let ring = [(1, 1), (0, 1), (0, 0), (1, 0)].map(|(back_e, back_f)| {
                            let mut cell = here;
                            cell[e] -= back_e;
                            cell[f] -= back_f;
                            (cell, back_e << e | back_f << f)
                        });
                        let mut outline = Vec::with_capacity(8);
                        let mut hub = 0;
                        for k in 0..4 {
                            let ((cell, corner), (after, _)) = (ring[k], ring[(k + 1) % 4]);
                            outline.push(served[slot[self.index(cell)] as usize][3 * corner + d]);
                            // Steps go along e, f, e, f; the side they cross spans d and the other.
                            let (across, along) = if k % 2 == 0 { (e, f) } else { (f, e) };
                            let (solid, open) = if inside { (here, next) } else { (next, here) };
                            let mut beside = solid;
                            beside[along] = if cell[along] < here[along] { here[along] - 1 } else { here[along] + 1 };
                            let mut opposite = beside;
                            opposite[d] = open[d];
                            if self.inside(opposite) && !self.inside(beside) {
                                let side = self.index(if cell[across] > after[across] { cell } else { after });
                                let id = *between.entry((side * 3 + across, self.index(solid))).or_insert_with(|| {
                                    let on = self.crossing(solid, open).midpoint(self.crossing(solid, beside));
                                    mesh.positions.push(on);
                                    mesh.positions.len() as u32 - 1
                                });
                                hub = outline.len();
                                outline.push(id);
                            }
                        }
                        if outline.len() == 4 {
                            let p = |i: usize| mesh.positions[outline[i] as usize];
                            hub = usize::from(p(1).distance_squared(p(3)) < p(0).distance_squared(p(2)));
                        }
                        let n = outline.len();
                        for k in 1..n - 1 {
                            let (b, c) = (outline[(hub + k) % n], outline[(hub + k + 1) % n]);
                            mesh.push_face(if inside { [outline[hub], b, c] } else { [outline[hub], c, b] });
                        }
                    }
                }
            }
        }
        mesh
    }

    /// One vertex for each sheet of surface in the cell, listed by the edges the sheet crosses.
    fn cell_vertices(&self, field: &Field, base: Node, mesh: &mut Mesh) -> Option<[u32; EDGES]> {
        let corner = |c: usize| [base[0] + (c & 1), base[1] + (c >> 1 & 1), base[2] + (c >> 2)];
        let inside: [bool; 8] = std::array::from_fn(|c| self.inside(corner(c)));
        if inside.iter().all(|i| *i == inside[0]) {
            return None;
        }
        // Edges crossed by one sheet, joined side by side. On a side with four crossings each inside
        // corner is cut off by itself; both cells that share the side see the same corners.
        let mut sheet: [usize; EDGES] = std::array::from_fn(|i| i);
        for side in SIDES {
            let edge = |k: usize| edge_between(side[k % 4], side[(k + 1) % 4]);
            let crossed: Vec<usize> =
                (0..4).filter(|k| inside[side[*k]] != inside[side[(k + 1) % 4]]).collect();
            let mut join = |a: usize, b: usize| {
                let (a, b) = (sheet[a], sheet[b]);
                sheet.iter_mut().filter(|s| **s == b).for_each(|s| *s = a);
            };
            match crossed[..] {
                [a, b] => join(edge(a), edge(b)),
                [_, _, _, _] => (0..4).filter(|k| inside[side[*k]]).for_each(|k| join(edge(k + 3), edge(k))),
                _ => {}
            }
        }

        let mut vertex = [u32::MAX; EDGES];
        let mut sums: Vec<(usize, DVec3, f64)> = Vec::new();
        for a in 0..8usize {
            for axis in 0..3 {
                let b = a | 1 << axis;
                if a == b || inside[a] == inside[b] {
                    continue;
                }
                let on = self.crossing(corner(a), corner(b));
                let root = sheet[edge_between(a, b)];
                match sums.iter_mut().find(|s| s.0 == root) {
                    Some(sum) => (sum.1, sum.2) = (sum.1 + on, sum.2 + 1.0),
                    None => sums.push((root, on, 1.0)),
                }
            }
        }
        let low = self.point(base);
        for (root, sum, n) in sums {
            let mut p = sum / n;
            // Slide onto the surface, but never out of the cell: neighbours must not cross.
            for _ in 0..2 {
                let step = field.normal(p, self.cell * 1e-3) * field.distance(p);
                p = (p - step).clamp(low + self.cell * 0.02, low + self.cell * 0.98);
            }
            for (edge, slot) in vertex.iter_mut().enumerate() {
                if sheet[edge] == root {
                    *slot = mesh.positions.len() as u32;
                }
            }
            mesh.positions.push(p);
        }
        Some(vertex)
    }
}

fn vertex_normals(field: &Field, mesh: &Mesh, cell: f64) -> Vec<DVec3> {
    let mut faces = vec![DVec3::ZERO; mesh.positions.len()];
    for (t, [a, b, c]) in mesh.triangles.iter().zip(mesh.corners()) {
        for i in t {
            faces[*i as usize] += (b - a).cross(c - a);
        }
    }
    mesh.positions
        .iter()
        .zip(faces)
        .map(|(p, face)| {
            let slope = field.normal(*p, cell * 0.05);
            let around = face.normalize_or(DVec3::Z);
            // On a sharp crease the slope can be undefined; the faces around it are not.
            if slope.dot(around) > 0.0 { slope } else { around }
        })
        .collect()
}
