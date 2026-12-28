//! Paths read by arc length, so what travels one keeps a true speed through every bend.
use kurbo::{BezPath, ParamCurve, PathEl, PathSeg, Point, Shape};

/// Samples per curved segment.
const SAMPLES: usize = 64;
/// The most segments one path may have.
pub const MAX_SEGMENTS: usize = 200;

/// One straight stretch of the sampled path.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stretch {
    /// Arc length where it starts.
    from: f64,
    length: f64,
    a: [f64; 2],
    b: [f64; 2],
    /// Heading in degrees where it starts and ends, unwrapped so it never leaps by a turn.
    heading: [f64; 2],
}

/// A path as a table from arc length to position and heading.
#[derive(Debug, Clone, PartialEq)]
pub struct PathTable {
    stretches: Vec<Stretch>,
    length: f64,
}

impl PathTable {
    /// `None` when the path has no length. Only the first subpath is travelled.
    pub fn new(path: &BezPath) -> Option<Self> {
        let mut table = Self { stretches: Vec::new(), length: 0.0 };
        let mut end: Option<Point> = None;
        for segment in path.segments().take(MAX_SEGMENTS) {
            if end.is_some_and(|e| e.distance(segment.start()) > 1e-6) {
                break;
            }
            end = Some(segment.end());
            table.push(&segment);
        }
        (table.length > 1e-6 && table.length.is_finite()).then_some(table)
    }

    fn push(&mut self, segment: &PathSeg) {
        let count = if matches!(segment, PathSeg::Line(_)) { 1 } else { SAMPLES };
        let points: Vec<Point> = (0..=count).map(|i| segment.eval(i as f64 / count as f64)).collect();
        let chords: Vec<(Point, Point)> =
            points.windows(2).map(|w| (w[0], w[1])).filter(|(a, b)| a.distance(*b) > 1e-9).collect();
        let mut last = self.stretches.last().map(|s| s.heading[1]);
        let mut angles: Vec<f64> = Vec::with_capacity(chords.len());
        for (a, b) in &chords {
            let raw = (b.y - a.y).atan2(b.x - a.x).to_degrees();
            let turned = last.map_or(raw, |l| raw + ((l - raw) / 360.0).round() * 360.0);
            last = Some(turned);
            angles.push(turned);
        }
        // Inside a curve the heading is the mean of its neighbours; at its ends it is the tangent,
        // so two curves that join smoothly turn smoothly and a corner stays sharp.
        let tangent = |from: f64, to: f64, near: f64| {
            let (a, b) = (segment.eval(from), segment.eval(to));
            if count == 1 || a.distance(b) < 1e-9 {
                return near;
            }
            let raw = (b.y - a.y).atan2(b.x - a.x).to_degrees();
            raw + ((near - raw) / 360.0).round() * 360.0
        };
        for (i, (a, b)) in chords.iter().enumerate() {
            let start = if i == 0 { tangent(0.0, 1e-3, angles[0]) } else { (angles[i - 1] + angles[i]) * 0.5 };
            let end = angles.get(i + 1).map_or_else(|| tangent(1.0 - 1e-3, 1.0, angles[i]), |next| (angles[i] + next) * 0.5);
            let length = a.distance(*b);
            self.stretches.push(Stretch {
                from: self.length,
                length,
                a: [a.x, a.y],
                b: [b.x, b.y],
                heading: [start, end],
            });
            self.length += length;
        }
    }

    pub fn length(&self) -> f64 {
        self.length
    }

    fn find(&self, progress: f64) -> (&Stretch, f64) {
        let at = progress.clamp(0.0, 1.0) * self.length;
        let index = self.stretches.partition_point(|s| s.from <= at).saturating_sub(1);
        let stretch = &self.stretches[index];
        (stretch, ((at - stretch.from) / stretch.length).clamp(0.0, 1.0))
    }

    /// The point `progress` (`0..=1`) of the way along, by distance travelled.
    pub fn point(&self, progress: f64) -> [f64; 2] {
        let (s, u) = self.find(progress);
        [s.a[0] + (s.b[0] - s.a[0]) * u, s.a[1] + (s.b[1] - s.a[1]) * u]
    }

    /// Which way the path runs there, in degrees; 0 is right and 90 is down.
    pub fn heading(&self, progress: f64) -> f64 {
        let (s, u) = self.find(progress);
        s.heading[0] + (s.heading[1] - s.heading[0]) * u
    }
}

/// A path through `points`: straight, or a smooth curve (Catmull-Rom) that touches each one.
pub fn through(points: &[[f64; 2]], smooth: bool, closed: bool) -> BezPath {
    let mut path = BezPath::new();
    let n = points.len();
    if n < 2 {
        return path;
    }
    let at = |i: isize| -> Point {
        let i = if closed { i.rem_euclid(n as isize) } else { i.clamp(0, n as isize - 1) };
        Point::new(points[i as usize][0], points[i as usize][1])
    };
    path.move_to(at(0));
    let spans = if closed { n } else { n - 1 } as isize;
    for i in 0..spans {
        let (before, a, b, after) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        if smooth {
            path.curve_to(a + (b - before) / 6.0, b - (after - a) / 6.0, b);
        } else {
            path.line_to(b);
        }
    }
    if closed {
        path.close_path();
    }
    path
}

/// The path SVG data describes; `None` when it is not path data.
pub fn from_svg(data: &str) -> Option<BezPath> {
    BezPath::from_svg(data).ok().filter(|p| p.is_finite())
}

/// The path about its own centre, and where that centre is.
pub fn centred(path: &BezPath) -> (BezPath, [f64; 2]) {
    let centre = path.bounding_box().center();
    (kurbo::Affine::translate(-centre.to_vec2()) * path.clone(), [centre.x, centre.y])
}

/// SVG path data to a tenth of a unit.
pub fn svg_data(path: &BezPath) -> String {
    let p = |p: &Point| format!("{} {}", tenth(p.x), tenth(p.y));
    let parts: Vec<String> = path
        .elements()
        .iter()
        .map(|el| match el {
            PathEl::MoveTo(a) => format!("M{}", p(a)),
            PathEl::LineTo(a) => format!("L{}", p(a)),
            PathEl::QuadTo(a, b) => format!("Q{} {}", p(a), p(b)),
            PathEl::CurveTo(a, b, c) => format!("C{} {} {}", p(a), p(b), p(c)),
            PathEl::ClosePath => "Z".to_string(),
        })
        .collect();
    parts.concat()
}

fn tenth(v: f64) -> f64 {
    // `+ 0.0` turns -0 into 0.
    (v * 10.0).round() / 10.0 + 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_time_is_equal_distance_on_every_kind_of_path() {
        let paths = [
            ("polyline", through(&[[0.0, 0.0], [10.0, 0.0], [10.0, 200.0], [300.0, 200.0]], false, false)),
            ("smooth", through(&[[0.0, 0.0], [20.0, 120.0], [200.0, -40.0], [400.0, 90.0]], true, false)),
            ("closed", through(&[[0.0, 0.0], [100.0, 0.0], [100.0, 60.0]], true, true)),
            // Handles bunched at one end: by parameter, this runs at wildly uneven speed.
            ("uneven", BezPath::from_svg("M0 0C1 0 2 0 400 300").unwrap()),
        ];
        for (name, path) in paths {
            let table = PathTable::new(&path).unwrap();
            let steps = 200;
            let mean = table.length() / f64::from(steps);
            for i in 0..steps {
                let u = |i: i32| f64::from(i) / f64::from(steps);
                // The distance along the curve itself, not the chord across a corner.
                let travelled: f64 = (0..16)
                    .map(|k| {
                        let at = |k: i32| table.point(u(i) + (u(i + 1) - u(i)) * f64::from(k) / 16.0);
                        let (a, b) = (at(k), at(k + 1));
                        (a[0] - b[0]).hypot(a[1] - b[1])
                    })
                    .sum();
                assert!((travelled - mean).abs() < mean * 0.02, "{name} step {i}: {travelled} against {mean}");
            }
            let drawn: f64 = path.segments().map(|s| kurbo::ParamCurveArclen::arclen(&s, 1e-6)).sum();
            assert!((table.length() - drawn).abs() < drawn * 1e-3, "{name}");
        }
        assert_eq!(PathTable::new(&through(&[[5.0, 5.0], [5.0, 5.0]], true, false)), None);
    }

    #[test]
    fn heading_follows_the_path_and_never_leaps_a_turn() {
        let ring: Vec<[f64; 2]> =
            (0..8).map(|i| (f64::from(i) * 45.0).to_radians()).map(|a| [100.0 * a.cos(), 100.0 * a.sin()]).collect();
        let table = PathTable::new(&through(&ring, true, true)).unwrap();
        let headings: Vec<f64> = (0..=400).map(|i| table.heading(f64::from(i) / 400.0)).collect();
        assert!(headings.windows(2).all(|w| (w[1] - w[0]).abs() < 5.0));
        assert!((headings[400] - headings[0] - 360.0).abs() < 5.0, "one lap is one turn");
    }
}
