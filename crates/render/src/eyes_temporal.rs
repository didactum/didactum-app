//! Eyes for motion: watches a compiled scene frame by frame and names what a learner could not
//! follow, each with the change that fixes it. The checks and most limits follow nakkash's
//! (judder, text hold, easing, crowd, flash); see the crate's third-party notices.
use std::collections::{BTreeMap, BTreeSet};

use crate::motion::eval::{EvaluatedElement, EvaluatedFrame, SEEN};
use crate::motion::tracks::{prop, Swatch};
use crate::motion::{eval_frame, Element, Scene, Shape};

const FPS: f64 = 60.0;
/// The Stage pane, in CSS pixels. Sizes and speeds are judged as they look there.
pub const PANE_PX: f64 = 520.0;

/// The farthest the eye follows in one frame.
const LEAP_PX: f64 = 40.0;
/// A lone step this long, and this many times the steps around it, is a jump.
const JOLT_PX: f64 = 6.0;
const JOLT_RATIO: f64 = 6.0;
const READ_LEAST_SECS: f64 = 1.2;
const READ_WORD_SECS: f64 = 0.28;
/// A label counts as readable from this opacity.
const READABLE: f64 = 0.5;
/// Constant speed has a peak of 1 over its mean; an eased move is well above.
const EASED_PEAK: f64 = 1.4;
/// A move is prominent past this share of the pane.
const PROMINENT: f64 = 0.2;
const DRIFT_PX_PER_SEC: f64 = 60.0;
const OVERLAP_SHARE: f64 = 0.15;
const OVERLAP_SECS: f64 = 0.15;
const MOST_MOVERS: usize = 6;
const MOST_LABELS: usize = 10;
const CROWD_SECS: f64 = 0.4;
/// WCAG's general flash: a tenth of full luminance, with the darker side under 0.8, 3 a second.
const FLASH_CHANGE: f64 = 0.1;
const FLASH_DARK: f64 = 0.8;
const FLASHES_PER_SEC: usize = 3;
/// Smaller than this share of the view, a blink is a detail.
const FLASH_AREA: f64 = 0.002;
const SMALLEST_TEXT_PX: f64 = 11.0;
const STILL_SECS: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TemporalCode {
    Judder,
    TextHold,
    Easing,
    Crowd,
    Flash,
    SmallText,
    Still,
}

impl TemporalCode {
    pub const ALL: [Self; 7] =
        [Self::Judder, Self::TextHold, Self::Easing, Self::Crowd, Self::Flash, Self::SmallText, Self::Still];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Judder => "Judder",
            Self::TextHold => "TextHold",
            Self::Easing => "Easing",
            Self::Crowd => "Crowd",
            Self::Flash => "Flash",
            Self::SmallText => "SmallText",
            Self::Still => "Still",
        }
    }

    /// Whether the learner is harmed or shown nothing, rather than shown something rough.
    pub fn is_broken(self) -> bool {
        matches!(self, Self::Flash | Self::SmallText | Self::Still)
    }
}

/// One defect, on the line that drew the thing it is about (0 for the whole scene).
#[derive(Debug, Clone, PartialEq)]
pub struct TemporalFinding {
    pub code: TemporalCode,
    pub line: u32,
    pub secs: f64,
    /// What is wrong, then `fix:` and the change to make, on one line.
    pub message: String,
}

/// Watches the whole scene. At most one finding per kind for each thing an author drew.
pub fn review(scene: &Scene) -> Vec<TemporalFinding> {
    if scene.elements.is_empty() {
        return Vec::new();
    }
    let count = (scene.secs * FPS).round().max(1.0) as usize;
    let frames: Vec<EvaluatedFrame<'_>> = (0..=count).map(|i| eval_frame(scene, i as f64 / FPS)).collect();
    let mut watch = Watch { scene, frames, px: PANE_PX / scene.view[0], found: Vec::new(), seen: BTreeSet::new() };
    for index in 0..scene.elements.len() {
        watch.judder(index);
        watch.text(index);
        watch.easing(index);
        watch.flash(index);
    }
    watch.crowd();
    watch.still();
    watch.found.sort_by(|a, b| a.secs.total_cmp(&b.secs).then(a.code.cmp(&b.code)));
    watch.found
}

struct Watch<'a> {
    scene: &'a Scene,
    frames: Vec<EvaluatedFrame<'a>>,
    /// Pane pixels in a view unit.
    px: f64,
    found: Vec<TemporalFinding>,
    seen: BTreeSet<(TemporalCode, String)>,
}

fn secs(frame: usize) -> f64 {
    frame as f64 / FPS
}

fn moves_itself(element: &Element) -> bool {
    [prop::POS, prop::X, prop::Y].iter().any(|row| !element.tracks[*row].spans.is_empty())
}

/// `[from, to)` runs of frames where `test` holds.
fn runs(count: usize, test: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for i in 0..=count {
        match (i < count && test(i), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                out.push((from, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

impl<'a> Watch<'a> {
    fn report(&mut self, code: TemporalCode, element: Option<&Element>, frame: usize, message: String) {
        let source = element.map_or(String::new(), |e| e.source.clone());
        if self.seen.insert((code, source)) {
            self.found.push(TemporalFinding {
                code,
                line: element.map_or(0, |e| e.line),
                secs: secs(frame),
                message: format!("{}: {message}", code.as_str()),
            });
        }
    }

    fn at(&self, frame: usize, index: usize) -> &EvaluatedElement<'a> {
        &self.frames[frame].elements[index]
    }

    fn shown(&self, frame: usize, index: usize) -> bool {
        self.at(frame, index).visibility() >= SEEN
    }

    /// Pane pixels each frame moved the element, measured at its position and any joint. `None`
    /// where it is not on show, or where the author cut.
    fn steps(&self, index: usize) -> Vec<Option<f64>> {
        let cuts = self.cuts(index);
        (1..self.frames.len())
            .map(|i| {
                let (t0, t1) = (secs(i - 1), secs(i));
                let cut = cuts.iter().any(|c| *c > t0 + 1e-9 && *c <= t1 + 1e-9);
                if cut || !self.shown(i - 1, index) || !self.shown(i, index) {
                    return None;
                }
                let (a, b) = (self.at(i - 1, index), self.at(i, index));
                let far = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
                let joint = match (a.limb, b.limb) {
                    (Some(a), Some(b)) => far(a.joint, b.joint).max(far(a.tip, b.tip)),
                    _ => 0.0,
                };
                let end = if matches!(a.element.shape, Shape::Line { .. }) { far(a.end, b.end) } else { 0.0 };
                Some(far(a.pos, b.pos).max(joint).max(end) * self.px)
            })
            .collect()
    }

    /// When the element, or anything that carries it, is cut to a new place on purpose.
    fn cuts(&self, index: usize) -> Vec<f64> {
        let mut out = Vec::new();
        let mut open = vec![index];
        let reach = match self.scene.elements[index].reach {
            Some(crate::motion::scene::Reach::Element(i)) => Some(i),
            _ => None,
        };
        open.extend(reach);
        while let Some(i) = open.pop() {
            let element = &self.scene.elements[i];
            for row in [prop::POS, prop::X, prop::Y, prop::END] {
                out.extend(element.tracks[row].spans.iter().filter(|s| s.is_cut()).map(|s| s.start + element.delay));
            }
            open.extend(element.parent);
        }
        out
    }

    fn judder(&mut self, index: usize) {
        let steps = self.steps(index);
        let near = |i: Option<usize>| i.and_then(|i| steps.get(i).copied().flatten()).unwrap_or(0.0);
        let jump = (0..steps.len()).find_map(|i| {
            let step = steps[i]?;
            let around = near(i.checked_sub(1)).max(near(Some(i + 1)));
            (step > LEAP_PX || (step > JOLT_PX && step > around * JOLT_RATIO)).then_some((i, step))
        });
        if let Some((i, step)) = jump {
            let element = &self.scene.elements[index];
            let at = secs(i + 1);
            let fix = if matches!(element.shape, Shape::Limb { .. }) {
                "leave pole: out, or put it where what the limb reaches for never crosses it.".to_string()
            } else {
                format!("start from where it was and give the move longer, or cut on purpose with one time: anim {} pos {at:.1} X,Y.", element.source)
            };
            let message = format!("\"{}\" jumps {step:.0}px in one frame at {at:.1}s. fix: {fix}", element.source);
            self.report(TemporalCode::Judder, Some(element), i + 1, message);
        }
    }

    fn text(&mut self, index: usize) {
        let element = &self.scene.elements[index];
        let Shape::Text { text, .. } = &element.shape else { return };
        let words = text.split_whitespace().count();
        if words == 0 {
            return;
        }
        let count = self.frames.len();
        let size = |i: usize| self.at(i, index).number(prop::SIZE) * self.at(i, index).number(prop::SCALE) * self.px;
        let largest = (0..count).filter(|i| self.shown(*i, index)).map(size).fold(0.0, f64::max);
        if largest > 0.0 && largest < SMALLEST_TEXT_PX - 0.05 {
            let needed = (SMALLEST_TEXT_PX / self.px).ceil();
            let message = format!("\"{text}\" is {largest:.0}px high in the lesson pane. fix: size:{needed} or more.");
            self.report(TemporalCode::SmallText, Some(element), 0, message);
        }
        let need = READ_LEAST_SECS.max(words as f64 * READ_WORD_SECS);
        // What is up at the end stays up: the player rests on its last frame.
        let short = runs(count, |i| self.at(i, index).visibility() >= READABLE)
            .into_iter()
            .filter(|(_, to)| *to < count || self.scene.looped)
            .map(|(from, to)| (from, secs(to - from)))
            .find(|(_, held)| *held < need - 1.5 / FPS);
        if let Some((from, held)) = short {
            let message = format!("\"{text}\" can be read for {held:.1}s and needs {need:.1}s. fix: fade it out {:.1}s later.", need - held);
            self.report(TemporalCode::TextHold, Some(element), from, message);
        }
    }

    /// A long move at one speed that stops dead.
    fn easing(&mut self, index: usize) {
        let element = &self.scene.elements[index];
        if !moves_itself(element) {
            return;
        }
        let steps = self.steps(index);
        let hard = runs(steps.len(), |i| steps[i].is_some_and(|s| s > 0.05)).into_iter().find(|(from, to)| {
            // It has to stop while still on show.
            let rests = steps.len() >= to + 3 && steps[*to..to + 3].iter().all(Option::is_some);
            let run: Vec<f64> = steps[*from..*to].iter().flatten().copied().collect();
            if !rests || run.len() < 6 {
                return false;
            }
            let travel: f64 = run.iter().sum();
            let mean = travel / run.len() as f64;
            let peak = run.iter().copied().fold(0.0, f64::max);
            // The last frame of a move may be a part step.
            let arrival = run[run.len() - 2];
            travel > PANE_PX * PROMINENT
                && mean * FPS > DRIFT_PX_PER_SEC
                && peak / mean < EASED_PEAK
                && (0.8..1.15).contains(&(arrival / mean))
        });
        if let Some((_, to)) = hard {
            let message = format!("\"{}\" runs at one speed and stops dead at {:.1}s. fix: ease:easeOut, or ease:easeInOut.", element.source, secs(to));
            self.report(TemporalCode::Easing, Some(element), to, message);
        }
    }

    fn flash(&mut self, index: usize) {
        let view = self.scene.view[0] * self.scene.view[1];
        let window = FPS as usize;
        for dark in [false, true] {
            let mut turns: Vec<usize> = Vec::new();
            let mut last: Option<f64> = None;
            let mut rising = None;
            for i in 0..self.frames.len() {
                let now = luminance_on_page(self.at(i, index), dark);
                let turned = last.map(|from| (now - from, now.min(from)));
                match (turned, rising) {
                    (None, _) => last = Some(now),
                    (Some((change, _)), Some(up)) if (change >= 0.0) == up => last = Some(now),
                    (Some((change, darker)), _) if change.abs() >= FLASH_CHANGE && darker < FLASH_DARK => {
                        turns.push(i);
                        rising = Some(change > 0.0);
                        last = Some(now);
                    }
                    _ => {}
                }
            }
            // A flash is a change and its return.
            let most = FLASHES_PER_SEC * 2;
            let fast = turns.windows(most + 1).find(|w| w[most] - w[0] <= window).map(|w| w[0]);
            let Some(at) = fast else { continue };
            let [x0, y0, x1, y1] = self.at(at, index).bounds();
            if (x1 - x0) * (y1 - y0) < view * FLASH_AREA {
                continue;
            }
            let element = &self.scene.elements[index];
            let message = format!(
                "\"{}\" flashes more than {FLASHES_PER_SEC} times a second from {:.1}s, which can trigger seizures. fix: let each change take 0.4s or more, or change it once.",
                element.source, secs(at)
            );
            self.report(TemporalCode::Flash, Some(element), at, message);
            return;
        }
    }

    fn crowd(&mut self) {
        let labels: Vec<usize> =
            (0..self.scene.elements.len()).filter(|i| matches!(self.scene.elements[*i].shape, Shape::Text { .. })).collect();
        let mut together: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut clash = None;
        let (mut busy, mut full) = (Vec::new(), Vec::new());
        for i in 0..self.frames.len() {
            let up: Vec<(usize, [f64; 4])> =
                labels.iter().filter(|l| self.at(i, **l).visibility() >= 0.3).map(|l| (*l, self.at(i, *l).bounds())).collect();
            full.push(up.len() > MOST_LABELS);
            for (n, (a, box_a)) in up.iter().enumerate() {
                for (b, box_b) in &up[n + 1..] {
                    let held = together.entry((*a, *b)).or_default();
                    *held = if overlap(box_a, box_b) > OVERLAP_SHARE { *held + 1 } else { 0 };
                    if clash.is_none() && *held as f64 >= OVERLAP_SECS * FPS {
                        clash = Some((i, *a, *b));
                    }
                }
            }
            // Copies of one thing move as one thing.
            let movers: BTreeSet<&str> = if i == 0 {
                BTreeSet::new()
            } else {
                (0..self.scene.elements.len())
                    .filter(|e| moves_itself(&self.scene.elements[*e]) && self.shown(i, *e))
                    .filter(|e| {
                        let (a, b) = (self.at(i - 1, *e).pos, self.at(i, *e).pos);
                        (a[0] - b[0]).hypot(a[1] - b[1]) * self.px * FPS > DRIFT_PX_PER_SEC
                    })
                    .map(|e| self.scene.elements[e].source.as_str())
                    .collect()
            };
            busy.push(movers.len() > MOST_MOVERS);
        }
        let long = |flags: &[bool]| {
            runs(flags.len(), |i| flags[i]).into_iter().find(|(a, b)| secs(b - a) >= CROWD_SECS).map(|(a, _)| a)
        };
        if let Some((i, a, b)) = clash {
            let word = |e: usize| match &self.scene.elements[e].shape {
                Shape::Text { text, .. } => text.clone(),
                _ => String::new(),
            };
            let message = format!("\"{}\" and \"{}\" cover each other at {:.1}s. fix: move one clear, or fade the first out before the second comes in.", word(a), word(b), secs(i));
            self.report(TemporalCode::Crowd, Some(&self.scene.elements[b]), i, message);
        } else if let Some(i) = long(&full) {
            self.report(TemporalCode::Crowd, None, i, format!("Over {MOST_LABELS} labels are up at {:.1}s. fix: fade out what the step no longer needs.", secs(i)));
        } else if let Some(i) = long(&busy) {
            self.report(TemporalCode::Crowd, None, i, format!("Over {MOST_MOVERS} things move at once at {:.1}s. fix: move them in turn, or repeat one of them.", secs(i)));
        }
    }

    fn still(&mut self) {
        let first = self.frames[0].hash;
        if self.scene.secs > STILL_SECS && self.frames.iter().all(|f| f.hash == first) {
            let message = format!("Nothing changes in {:.1}s. fix: give something a move: anim ID opacity 0..0.6 0->1.", self.scene.secs);
            self.report(TemporalCode::Still, None, 0, message);
        }
    }
}

/// The share of the smaller box the two have in common.
fn overlap(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let area = |r: &[f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
    let least = area(a).min(area(b));
    if least > 0.0 { w * h / least } else { 0.0 }
}

/// Relative luminance of the element as it shows on the page, in one theme.
fn luminance_on_page(element: &EvaluatedElement<'_>, dark: bool) -> f64 {
    let page = relative_luminance(Swatch::parse("bg").and_then(|s| s.rgb(dark)).unwrap_or([0; 3]));
    let fill = element.values[prop::FILL].paint();
    let paint = if fill.from == Swatch::None && fill.to == Swatch::None { element.values[prop::STROKE].paint() } else { fill };
    let of = |s: Swatch| s.rgb(dark).map_or(page, relative_luminance);
    let own = of(paint.from) + (of(paint.to) - of(paint.from)) * paint.mix;
    page + (own - page) * element.visibility()
}

fn relative_luminance([r, g, b]: [u8; 3]) -> f64 {
    let linear = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}
