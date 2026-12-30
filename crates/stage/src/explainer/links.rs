//! An arrow between two placed boxes: straight where the way is clear, bent round whatever is in
//! it, with its label put where it covers nothing.
use render::motion::eval::text_width;
use render::motion::path::from_svg;
use render::motion::tracks::prop;
use render::motion::{Rect, Shape, Value};

#[derive(Debug, Clone)]
pub struct Route {
    /// The stroke that draws on first, then (when bent) its head.
    pub shapes: Vec<(Shape, Vec<(usize, Value)>)>,
    pub label_at: Option<[f64; 2]>,
}

fn quad(a: [f64; 2], c: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    [0, 1].map(|i| u * u * a[i] + 2.0 * u * t * c[i] + t * t * b[i])
}

fn inside(r: &Rect, p: [f64; 2]) -> bool {
    p[0] > r.x - 4.0 && p[0] < r.x + r.w + 4.0 && p[1] > r.y - 4.0 && p[1] < r.y + r.h + 4.0
}

/// How many sampled points of a curve fall on something it should go round, or off the view.
fn hits(a: [f64; 2], c: [f64; 2], b: [f64; 2], others: &[Rect], view: [f64; 2]) -> usize {
    (1..40)
        .map(|i| quad(a, c, b, f64::from(i) / 40.0))
        .filter(|p| others.iter().any(|r| inside(r, *p)) || p[0] < 2.0 || p[1] < 2.0 || p[0] > view[0] - 2.0 || p[1] > view[1] - 2.0)
        .count()
}

/// Routes from `from` to `to` round `others`. `taken` collects label boxes so none share a spot.
pub fn route(
    from: Rect,
    to: Rect,
    others: &[Rect],
    taken: &mut Vec<Rect>,
    label: Option<(&str, f64)>,
    view: [f64; 2],
) -> Route {
    let (p, q) = (from.center(), to.center());
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let len = dx.hypot(dy).max(1.0);
    let normal = [-dy / len, dx / len];
    let mid = [(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5];
    // The straight way first, then wider and wider arcs to either side.
    let bend = |k: f64| {
        let c = [mid[0] + normal[0] * k, mid[1] + normal[1] * k];
        (from.exit(c, 4.0), c, to.exit(c, 5.0))
    };
    let (a, c, b) = [0.0, -90.0, 90.0, -160.0, 160.0, -240.0, 240.0]
        .iter()
        .map(|&k| bend(k))
        .min_by_key(|(a, c, b)| hits(*a, *c, *b, others, view))
        .unwrap_or_else(|| bend(0.0));

    let bent = (quad(a, c, b, 0.5)[0] - (a[0] + b[0]) * 0.5).hypot(quad(a, c, b, 0.5)[1] - (a[1] + b[1]) * 0.5) > 6.0;
    let ink = |set: &mut Vec<(usize, Value)>| set.push((prop::WEIGHT, Value::Scalar(2.0)));
    let arrow = |start: [f64; 2], end: [f64; 2]| {
        let mut set = vec![(prop::POS, Value::Vec2(start)), (prop::END, Value::Vec2(end))];
        ink(&mut set);
        (Shape::Line { arrow: true }, set)
    };
    let mut shapes = Vec::new();
    if bent {
        // The curve stops short and a straight head finishes it along the tangent.
        let near = quad(a, c, b, 0.94);
        let m = [a[0] + (c[0] - a[0]) * 0.94, a[1] + (c[1] - a[1]) * 0.94];
        let d = format!("M{:.1} {:.1}Q{:.1} {:.1} {:.1} {:.1}", a[0], a[1], m[0], m[1], near[0], near[1]);
        match from_svg(&d) {
            Some(path) => {
                let mut set = Vec::new();
                ink(&mut set);
                shapes.push((Shape::Path(path), set));
                shapes.push(arrow(near, b));
            }
            None => shapes.push(arrow(a, b)),
        }
    } else {
        shapes.push(arrow(a, b));
    }

    let label_at = label.map(|(text, size)| {
        let (w, h) = (text_width(text) * size + 4.0, size * 1.2);
        let boxed = |at: [f64; 2]| Rect { x: at[0] - w * 0.5, y: at[1] - h * 0.5, w, h };
        let mut best = (usize::MAX, quad(a, c, b, 0.5));
        // How far the label's middle must be from the line for its box to clear the stroke.
        let clear = (normal[0].abs() * w + normal[1].abs() * h) * 0.5 + 2.0;
        // Below a flat line first: the arc bowing over a row is above it.
        let under = if normal[1] < 0.0 { -1.0 } else { 1.0 };
        for t in [0.5, 0.36, 0.64] {
            for (side, extra) in [(1.0, 0.0), (-1.0, 0.0), (1.0, 14.0), (-1.0, 14.0), (1.0, 32.0), (-1.0, 32.0)] {
                let on = quad(a, c, b, t);
                let push = under * side * (clear + extra);
                let at = [on[0] + normal[0] * push, on[1] + normal[1] * push];
                let r = boxed(at);
                let off = r.x < 0.0 || r.y < 0.0 || r.x + r.w > view[0] || r.y + r.h > view[1];
                let clashes = [from, to].iter().chain(others).chain(taken.iter()).filter(|o| o.overlaps(&r)).count()
                    + usize::from(off) * 10;
                if clashes < best.0 {
                    best = (clashes, at);
                }
            }
        }
        taken.push(boxed(best.1));
        best.1
    });
    Route { shapes, label_at }
}
