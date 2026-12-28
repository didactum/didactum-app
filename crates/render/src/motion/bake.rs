//! The scene as the player reads it: numbers with straight lines between them. Springs, curves,
//! paths and joints are already worked out, so the player needs no maths of its own.
use std::collections::BTreeMap;

use serde::Serialize;

use super::eval::{eval_element, EvaluatedElement};
use super::scene::{Anchor, Element, Reach, Scene, Shape};
use super::tracks::{prop, Paint, Swatch};

/// Bumped when a baked film changes meaning.
pub const FILM_VERSION: u8 = 1;
const SAMPLE_HZ: f64 = 60.0;

/// One number a shape is drawn from: its name in the film, its default (left out when it holds),
/// and how far a straight line may stray from the true curve.
struct Channel {
    name: &'static str,
    rest: f64,
    tolerance: f64,
    applies: fn(&Shape) -> bool,
    read: fn(&EvaluatedElement<'_>) -> f64,
}

const fn channel(
    name: &'static str,
    rest: f64,
    tolerance: f64,
    applies: fn(&Shape) -> bool,
    read: fn(&EvaluatedElement<'_>) -> f64,
) -> Channel {
    Channel { name, rest, tolerance, applies, read }
}

const LIMB: fn(&Shape) -> bool = |s| matches!(s, Shape::Limb { .. });
const LINE: fn(&Shape) -> bool = |s| matches!(s, Shape::Line { .. });

const CHANNELS: &[Channel] = &[
    channel("x", f64::NAN, 0.1, |_| true, |e| e.pos[0]),
    channel("y", f64::NAN, 0.1, |_| true, |e| e.pos[1]),
    channel("ex", f64::NAN, 0.1, LINE, |e| e.end[0]),
    channel("ey", f64::NAN, 0.1, LINE, |e| e.end[1]),
    channel("jx", f64::NAN, 0.1, LIMB, |e| e.limb.map_or(e.pos[0], |l| l.joint[0])),
    channel("jy", f64::NAN, 0.1, LIMB, |e| e.limb.map_or(e.pos[1], |l| l.joint[1])),
    channel("tx", f64::NAN, 0.1, LIMB, |e| e.limb.map_or(e.pos[0], |l| l.tip[0])),
    channel("ty", f64::NAN, 0.1, LIMB, |e| e.limb.map_or(e.pos[1], |l| l.tip[1])),
    channel("rotate", 0.0, 0.2, |s| s.takes(prop::ROTATE), |e| e.rotate),
    channel("scale", 1.0, 0.004, |s| s.takes(prop::SCALE), |e| e.number(prop::SCALE)),
    channel("opacity", 1.0, 0.008, |_| true, |e| e.number(prop::OPACITY)),
    channel("draw", 1.0, 0.004, |s| s.takes(prop::DRAW), |e| e.number(prop::DRAW)),
    channel("r", f64::NAN, 0.1, |s| s.takes(prop::R), |e| e.number(prop::R)),
    channel("w", f64::NAN, 0.1, |s| s.takes(prop::W), |e| e.number(prop::W)),
    channel("h", f64::NAN, 0.1, |s| s.takes(prop::H), |e| e.number(prop::H)),
    channel("size", f64::NAN, 0.1, |s| s.takes(prop::SIZE), |e| e.number(prop::SIZE)),
    channel("weight", f64::NAN, 0.05, |_| true, |e| e.number(prop::WEIGHT)),
];

/// `[secs, value, secs, value, ...]`. Two entries at one moment are a cut.
type Knots = Vec<f64>;
/// `[secs, from, to, mix]`: `to` over `from` by `mix`.
type PaintKnot = (f64, String, String, f64);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FilmStep {
    pub t: f64,
    pub rest: f64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FilmPart {
    pub id: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corner: Option<f64>,
    /// Channels that hold one value.
    pub hold: BTreeMap<&'static str, f64>,
    /// Channels that change.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub run: BTreeMap<&'static str, Knots>,
    pub fill: Vec<PaintKnot>,
    pub stroke: Vec<PaintKnot>,
}

/// The shortest stillness, in seconds, that is kept as one.
const SHORTEST_HOLD: f64 = 0.1;

/// The whole film, ready for `<didactum-motion>`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Film {
    pub version: u8,
    pub view: [f64; 2],
    pub secs: f64,
    #[serde(rename = "loop")]
    pub looped: bool,
    pub steps: Vec<FilmStep>,
    pub parts: Vec<FilmPart>,
}

pub fn bake(scene: &Scene) -> Film {
    Film {
        version: FILM_VERSION,
        view: scene.view,
        secs: millis(scene.secs),
        looped: scene.looped,
        steps: scene
            .steps
            .iter()
            .map(|s| FilmStep { t: millis(s.at), rest: millis(s.rest), label: s.label.clone() })
            .collect(),
        parts: scene.elements.iter().map(|e| part(scene, e)).collect(),
    }
}

fn part(scene: &Scene, element: &Element) -> FilmPart {
    // `(when it is shown, what it is then)`; the frame just before a boundary carries its time.
    let samples: Vec<(f64, EvaluatedElement<'_>)> =
        sample_times(scene, element).into_iter().map(|(at, read)| (millis(at), eval_element(scene, element, read))).collect();

    let (mut hold, mut run) = (BTreeMap::new(), BTreeMap::new());
    for channel in CHANNELS.iter().filter(|c| (c.applies)(&element.shape)) {
        let points: Vec<(f64, f64)> = samples.iter().map(|(t, e)| (*t, (channel.read)(e))).collect();
        let knots = simplify(&points, channel.tolerance);
        if let [(_, only)] = knots[..] {
            if round(only) != channel.rest {
                hold.insert(channel.name, round(only));
            }
        } else {
            run.insert(channel.name, knots.iter().flat_map(|(t, v)| [*t, round(*v)]).collect());
        }
    }
    let paint = |row: usize| paint_knots(&samples.iter().map(|(t, e)| (*t, e.values[row].paint())).collect::<Vec<_>>());
    let (text, anchor) = match &element.shape {
        Shape::Text { text, anchor } => (
            Some(text.clone()),
            match anchor {
                Anchor::Start => Some("start"),
                Anchor::Middle => None,
                Anchor::End => Some("end"),
            },
        ),
        _ => (None, None),
    };
    FilmPart {
        id: element.id.clone(),
        kind: element.shape.name(),
        text,
        anchor,
        d: matches!(element.shape, Shape::Path(_)).then(|| element.data.clone()),
        corner: match element.shape {
            Shape::Rect { corner } if corner > 0.0 => Some(round(corner)),
            _ => None,
        },
        hold,
        run,
        fill: paint(prop::FILL),
        stroke: paint(prop::STROKE),
    }
}

/// The moments worth reading: 60 a second while something that moves this element is moving, and
/// both sides of every key. Each is `(shown at, read at)`.
fn sample_times(scene: &Scene, element: &Element) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut add = |e: &Element, all: bool| {
        for (row, track) in e.tracks.iter().enumerate() {
            if all || matches!(row, prop::POS | prop::X | prop::Y) {
                spans.extend(track.spans.iter().map(|s| (s.start + e.delay, s.end + e.delay)));
            }
        }
    };
    add(element, true);
    let mut follow = |mut from: Option<usize>| {
        while let Some(i) = from {
            add(&scene.elements[i], false);
            from = scene.elements[i].parent;
        }
    };
    follow(element.parent);
    if let Some(Reach::Element(i)) = element.reach {
        follow(Some(i));
    }
    let mut times = vec![(0.0, 0.0)];
    for (start, end) in spans {
        for key in [start, end] {
            if key > 0.0 && key <= scene.secs {
                times.extend([(key, (key - 1e-6).max(0.0)), (key, key)]);
            }
        }
        let first = (start.max(0.0) * SAMPLE_HZ).ceil() as i64;
        let last = (end.min(scene.secs) * SAMPLE_HZ).floor() as i64;
        times.extend((first..=last).map(|i| i as f64 / SAMPLE_HZ).map(|t| (t, t)));
    }
    times.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    times.dedup();
    times
}

/// The fewest points whose straight lines stay within `tolerance` of every point (Ramer, Douglas
/// and Peucker, by value). A jump inside one moment stays a jump. One point means it never changes.
fn simplify(points: &[(f64, f64)], tolerance: f64) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    let mut start = 0;
    for i in 1..=points.len() {
        let jump = i < points.len() && points[i].0 == points[i - 1].0 && (points[i].1 - points[i - 1].1).abs() > tolerance;
        if i == points.len() || jump {
            keep(&points[start..i], tolerance, &mut out);
            start = i;
        }
    }
    let first = out[0].1;
    if out.iter().all(|(_, v)| (v - first).abs() <= tolerance * 0.5) {
        out.truncate(1);
    }
    out
}

fn keep(points: &[(f64, f64)], tolerance: f64, out: &mut Vec<(f64, f64)>) {
    let mut kept = vec![false; points.len()];
    let last = points.len() - 1;
    (kept[0], kept[last]) = (true, true);
    // A hold is exact: what waits must not creep toward where it is going, however slightly.
    let mut from = 0;
    for i in 1..=points.len() {
        if i == points.len() || (points[i].1 - points[from].1).abs() > 1e-9 {
            if points[i - 1].0 - points[from].0 >= SHORTEST_HOLD {
                (kept[from], kept[i - 1]) = (true, true);
            }
            from = i;
        }
    }
    let ends: Vec<usize> = (0..=last).filter(|i| kept[*i]).collect();
    let mut open: Vec<(usize, usize)> = ends.windows(2).map(|w| (w[0], w[1])).collect();
    while let Some((a, b)) = open.pop() {
        let ((t0, v0), (t1, v1)) = (points[a], points[b]);
        let (mut worst, mut at) = (tolerance, None);
        for (i, (t, v)) in points.iter().enumerate().take(b).skip(a + 1) {
            let line = if t1 > t0 { v0 + (v1 - v0) * (t - t0) / (t1 - t0) } else { v0 };
            if (v - line).abs() > worst {
                (worst, at) = ((v - line).abs(), Some(i));
            }
        }
        if let Some(i) = at {
            kept[i] = true;
            open.extend([(a, i), (i, b)]);
        }
    }
    out.extend(points.iter().zip(kept).filter(|(_, k)| *k).map(|(p, _)| *p));
}

/// Paint keeps its two ends as names, so only the mix between one pair is simplified.
fn paint_knots(samples: &[(f64, Paint)]) -> Vec<PaintKnot> {
    let ends = |p: &Paint| if p.mix <= 0.0 { (p.from, p.from) } else if p.mix >= 1.0 { (p.to, p.to) } else { (p.from, p.to) };
    let mut out: Vec<(f64, Swatch, Swatch, f64)> = Vec::new();
    let mut start = 0;
    while start < samples.len() {
        let pair = ends(&samples[start].1);
        let mut end = start + 1;
        while end < samples.len() && ends(&samples[end].1) == pair {
            end += 1;
        }
        let run: Vec<(f64, f64)> = samples[start..end].iter().map(|(t, p)| (*t, if pair.0 == pair.1 { 0.0 } else { p.mix })).collect();
        if pair.0 == pair.1 {
            if out.last().is_none_or(|(_, a, b, _)| (*a, *b) != pair) {
                out.push((run[0].0, pair.0, pair.1, 0.0));
            }
        } else {
            let mut knots = Vec::new();
            keep(&run, 0.01, &mut knots);
            out.extend(knots.into_iter().map(|(t, mix)| (t, pair.0, pair.1, mix)));
        }
        start = end;
    }
    out.into_iter().map(|(t, a, b, mix)| (t, a.name(), b.name(), (mix * 1000.0).round() / 1000.0)).collect()
}

fn millis(t: f64) -> f64 {
    (t * 1000.0).round() / 1000.0
}

fn round(v: f64) -> f64 {
    // `+ 0.0` turns -0 into 0.
    (v * 1000.0).round() / 1000.0 + 0.0
}
