//! Keeps a projected view inside its box: zoomed geometry is cut at the edges, and labels move
//! clear of each other without leaving.
use glam::{dvec2, DVec2};

use super::auto::Rect;
use super::prim3d::{Facet, FacetShape, LABEL_SIZE};

/// The part of `a..b` inside the box (Liang–Barsky): its two ends, and whether each was cut.
fn segment(a: DVec2, b: DVec2, lo: DVec2, hi: DVec2) -> Option<([DVec2; 2], [bool; 2])> {
    let d = b - a;
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-d.x, a.x - lo.x), (d.x, hi.x - a.x), (-d.y, a.y - lo.y), (d.y, hi.y - a.y)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    let cut = [t0 > 0.0, t1 < 1.0];
    (t0 <= t1).then(|| ([if cut[0] { a + d * t0 } else { a }, if cut[1] { a + d * t1 } else { b }], cut))
}

/// A closed outline cut to the box (Sutherland–Hodgman).
fn polygon(points: &[DVec2], lo: DVec2, hi: DVec2) -> Vec<DVec2> {
    let mut out = points.to_vec();
    for (axis, limit, sign) in [(0, lo.x, 1.0), (0, hi.x, -1.0), (1, lo.y, 1.0), (1, hi.y, -1.0)] {
        let inside = |p: DVec2| (p[axis] - limit) * sign >= 0.0;
        let input = std::mem::take(&mut out);
        for (i, &p) in input.iter().enumerate() {
            let before = input[(i + input.len() - 1) % input.len()];
            if inside(p) != inside(before) {
                out.push(before.lerp(p, (limit - before[axis]) / (p[axis] - before[axis])));
            }
            if inside(p) {
                out.push(p);
            }
        }
    }
    out
}

/// Open strokes cut to the box; a stroke that leaves and comes back is two.
fn strokes(runs: &[Vec<DVec2>], lo: DVec2, hi: DVec2) -> Vec<Vec<DVec2>> {
    let mut out: Vec<Vec<DVec2>> = Vec::new();
    for run in runs {
        let mut joins = false;
        for pair in run.windows(2) {
            let Some(([a, b], cut)) = segment(pair[0], pair[1], lo, hi) else {
                joins = false;
                continue;
            };
            match out.last_mut() {
                Some(last) if joins && !cut[0] => last.push(b),
                _ => out.push(vec![a, b]),
            }
            joins = !cut[1];
        }
    }
    out
}

/// What is left of a shape inside the box. Labels are placed, not cut.
fn shape(shape: &FacetShape, lo: DVec2, hi: DVec2) -> Option<FacetShape> {
    match shape {
        FacetShape::Polygon(points) => {
            Some(polygon(points, lo, hi)).filter(|p| p.len() >= 3).map(FacetShape::Polygon)
        }
        FacetShape::Strokes(runs) => Some(strokes(runs, lo, hi)).filter(|r| !r.is_empty()).map(FacetShape::Strokes),
        // An arrow whose tip is out of view has no head to show.
        FacetShape::Arrow(a, b) => segment(*a, *b, lo, hi).map(|([a, b], cut)| {
            if cut[1] {
                FacetShape::Strokes(vec![vec![a, b]])
            } else {
                FacetShape::Arrow(a, b)
            }
        }),
        FacetShape::Label(..) => Some(shape.clone()),
    }
}

/// Cuts every facet to `into`, dropping what lies wholly outside it.
pub(super) fn clip(facets: &mut Vec<Facet>, into: Rect) {
    let (lo, hi) = (dvec2(into.x, into.y), dvec2(into.x + into.w, into.y + into.h));
    facets.retain_mut(|f| match shape(&f.shape, lo, hi) {
        Some(kept) => {
            f.shape = kept;
            true
        }
        None => false,
    });
}

/// A label that would sit on another steps down, or up where there is no room below, and none
/// leaves `into`.
pub(super) fn place_labels(facets: &mut [Facet], into: Rect) {
    // Something wider than the box is centred on it.
    let keep = |v: f64, lo: f64, hi: f64| if lo <= hi { v.clamp(lo, hi) } else { (lo + hi) * 0.5 };
    let mut taken: Vec<(DVec2, f64)> = Vec::new();
    for facet in facets {
        let FacetShape::Label(text, p) = &mut facet.shape else { continue };
        let half = super::eval::text_width(text) * LABEL_SIZE * 0.5;
        let start = *p;
        let at = |step: i32| {
            let y = start.y + f64::from(step) * LABEL_SIZE * 1.15;
            dvec2(
                keep(start.x, into.x + half, into.x + into.w - half),
                keep(y, into.y + LABEL_SIZE * 0.5, into.y + into.h - LABEL_SIZE * 0.5),
            )
        };
        let clear = |q: &DVec2| {
            !taken.iter().any(|(o, w)| (q.x - o.x).abs() < half + w && (q.y - o.y).abs() < LABEL_SIZE * 1.1)
        };
        *p = (0..=6).chain((1..=6).map(|k| -k)).map(at).find(clear).unwrap_or_else(|| at(0));
        taken.push((*p, half));
    }
}
