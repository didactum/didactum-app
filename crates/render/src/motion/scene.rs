//! A scene as data, and the compile step that turns it into tracks ready to evaluate.
use std::collections::BTreeMap;
use std::sync::Arc;

use kurbo::{BezPath, Shape as _};

use super::easing::Easing;
use super::path::{centred, svg_data, PathTable, MAX_SEGMENTS};
use super::tracks::{prop, property_index, Paint, Route, Span, Swatch, Track, Value, PROPERTIES, PROPERTY_COUNT};

pub const MAX_ELEMENTS: usize = 160;
pub const MAX_MOVES: usize = 240;
pub const MAX_STEPS: usize = 8;
pub const MAX_SECS: f64 = 30.0;
/// How long the last frame rests when no duration is given.
const TAIL_SECS: f64 = 1.0;
/// Moves that start this close together are one step.
const STEP_GAP: f64 = 0.4;
const GOLDEN_ANGLE: f64 = 137.507_764;

/// What an element draws. Its position is its centre, except where noted.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Circle,
    Rect { corner: f64 },
    /// Position is where the text is anchored: its middle, start or end.
    Text { text: String, anchor: Anchor },
    /// From its position to its `end`.
    Line { arrow: bool },
    Path(BezPath),
    /// Two bones from its position to whatever it reaches for.
    Limb { bones: [f64; 2], reach: ReachFor, pole: Option<[f64; 2]> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    Start,
    #[default]
    Middle,
    End,
}

impl Shape {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Circle => "circle",
            Self::Rect { .. } => "rect",
            Self::Text { .. } => "text",
            Self::Line { arrow: false } => "line",
            Self::Line { arrow: true } => "arrow",
            Self::Path(_) => "path",
            Self::Limb { .. } => "limb",
        }
    }

    /// Whether the property at `index` changes anything about this shape.
    pub fn takes(&self, index: usize) -> bool {
        match index {
            prop::END => matches!(self, Self::Line { .. }),
            prop::DRAW => matches!(self, Self::Line { .. } | Self::Path(_)),
            prop::R => matches!(self, Self::Circle),
            prop::W | prop::H => matches!(self, Self::Rect { .. }),
            prop::SIZE => matches!(self, Self::Text { .. }),
            prop::ROTATE | prop::SCALE => !matches!(self, Self::Limb { .. } | Self::Line { .. }),
            _ => true,
        }
    }

    /// The property an author's word means on this shape: `color` and `width` are the stroke's on a
    /// shape that is all stroke.
    pub fn property(&self, word: &str) -> Option<usize> {
        let stroke = self.is_stroke();
        match word.trim().to_ascii_lowercase().as_str() {
            "color" | "colour" => Some(if stroke { prop::STROKE } else { prop::FILL }),
            "w" | "width" if stroke => Some(prop::WEIGHT),
            "fill" if stroke && !matches!(self, Self::Path(_)) => Some(prop::STROKE),
            other => property_index(other),
        }
    }

    fn is_stroke(&self) -> bool {
        matches!(self, Self::Line { .. } | Self::Path(_) | Self::Limb { .. })
    }

    fn resting(&self, index: usize) -> Value {
        match index {
            prop::FILL if matches!(self, Self::Text { .. }) => Value::Color(Paint::flat(Swatch::FG)),
            prop::FILL if !self.is_stroke() => Value::Color(Paint::flat(Swatch::ACCENT)),
            prop::STROKE if self.is_stroke() => Value::Color(Paint::flat(Swatch::FG)),
            prop::WEIGHT if matches!(self, Self::Limb { .. }) => Value::Scalar(8.0),
            _ => PROPERTIES[index].resting(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReachFor {
    Point([f64; 2]),
    Element(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ElementSpec {
    pub line: u32,
    pub id: String,
    pub shape: Shape,
    /// Resting values by property row.
    pub set: Vec<(usize, Value)>,
    /// The element whose position this one is placed from.
    pub on: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Along {
    pub path: String,
    pub from: f64,
    pub to: f64,
    pub heading: bool,
}

/// One move: `property` of `target` goes to `to` between `start` and `end`.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveSpec {
    pub line: u32,
    pub target: String,
    pub property: usize,
    pub start: f64,
    pub end: f64,
    /// Where it starts; where the last move left it when `None`.
    pub from: Option<Value>,
    pub to: Value,
    pub ease: Easing,
    pub along: Option<Along>,
}

/// How the copies of a repeater are set out. The first copy of a row, grid or spiral stands on the
/// source; a ring stands around it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layout {
    Ring { radius: f64 },
    Row { gap: f64 },
    Grid { gap: f64, columns: usize },
    Spiral { gap: f64 },
}

impl Layout {
    /// The offset of copy `index` of `count`, and the way it faces, in degrees.
    pub fn place(self, index: usize, count: usize) -> ([f64; 2], f64) {
        let i = index as f64;
        let polar = |radius: f64, degrees: f64| {
            let a = degrees.to_radians();
            ([radius * a.cos(), radius * a.sin()], degrees)
        };
        match self {
            Self::Ring { radius } => polar(radius, -90.0 + 360.0 * i / count.max(1) as f64),
            Self::Spiral { gap } => polar(gap * i.sqrt(), i * GOLDEN_ANGLE),
            Self::Row { gap } => ([gap * i, 0.0], 0.0),
            Self::Grid { gap, columns } => {
                let columns = columns.max(1);
                ([gap * (index % columns) as f64, gap * (index / columns) as f64], 0.0)
            }
        }
    }
}

/// `count` copies of an element, each `stagger` seconds behind the one before.
#[derive(Debug, Clone, PartialEq)]
pub struct RepeatSpec {
    pub line: u32,
    pub id: String,
    pub source: String,
    pub count: usize,
    pub layout: Layout,
    pub stagger: f64,
    /// Whether each copy turns to face away from the middle of a ring or spiral.
    pub face: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneSpec {
    pub view: [f64; 2],
    pub secs: Option<f64>,
    pub looped: bool,
    pub steps: Vec<(f64, String)>,
    pub elements: Vec<ElementSpec>,
    pub moves: Vec<MoveSpec>,
    pub repeats: Vec<RepeatSpec>,
}

impl Default for SceneSpec {
    fn default() -> Self {
        Self {
            view: [480.0, 270.0],
            secs: None,
            looped: false,
            steps: Vec::new(),
            elements: Vec::new(),
            moves: Vec::new(),
            repeats: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reach {
    Point([f64; 2]),
    Element(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub id: String,
    /// The id the author wrote; copies of a repeater share their source's.
    pub source: String,
    pub line: u32,
    pub shape: Shape,
    /// One per row of [`PROPERTIES`].
    pub tracks: Arc<[Track]>,
    /// Seconds this copy runs behind.
    pub delay: f64,
    pub offset: [f64; 2],
    pub facing: f64,
    pub parent: Option<usize>,
    pub reach: Option<Reach>,
    /// SVG data of a path, about its centre.
    pub data: String,
    /// Half the width and height of a path.
    pub half: [f64; 2],
}

/// A named moment the learner can go to.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub at: f64,
    /// Where the step has played out: the frame that stands for it when nothing may move.
    pub rest: f64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub view: [f64; 2],
    pub secs: f64,
    pub looped: bool,
    pub steps: Vec<Step>,
    pub elements: Vec<Element>,
}

/// Something wrong with the source. The scene still compiles, without the part at fault.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub line: u32,
    pub broken: bool,
    pub message: String,
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn error(&mut self, line: u32, message: String) {
        self.0.push(Issue { line, broken: true, message });
    }

    fn warn(&mut self, line: u32, message: String) {
        self.0.push(Issue { line, broken: false, message });
    }
}

impl Scene {
    pub fn compile(spec: &SceneSpec) -> (Self, Vec<Issue>) {
        let mut issues = Issues::default();
        let mut at: BTreeMap<&str, usize> = BTreeMap::new();
        let mut sources: Vec<&ElementSpec> = Vec::new();
        for element in &spec.elements {
            if at.contains_key(element.id.as_str()) {
                issues.error(element.line, format!("Two things are called \"{0}\". fix: give the second its own name.", element.id));
            } else if sources.len() < MAX_ELEMENTS {
                at.insert(&element.id, sources.len());
                sources.push(element);
            } else {
                issues.error(element.line, format!("Over {MAX_ELEMENTS} elements; the rest are left out."));
                break;
            }
        }
        let repeats: BTreeMap<&str, &RepeatSpec> = spec.repeats.iter().map(|r| (r.id.as_str(), r)).collect();
        // A move may name a repeater; it then moves every copy.
        let resolve = |id: &str| at.get(id).copied().or_else(|| at.get(repeats.get(id)?.source.as_str()).copied());

        let mut moves: Vec<Vec<&MoveSpec>> = vec![Vec::new(); sources.len()];
        for m in spec.moves.iter().take(MAX_MOVES) {
            match resolve(&m.target) {
                Some(index) if sources[index].shape.takes(m.property) => moves[index].push(m),
                Some(index) => issues.error(
                    m.line,
                    format!("A {} has no {} to move.", sources[index].shape.name(), PROPERTIES[m.property].name),
                ),
                None => issues.error(m.line, format!("Nothing is called \"{}\". fix: draw it on a line above.", m.target)),
            }
        }
        if let Some(extra) = spec.moves.get(MAX_MOVES) {
            issues.error(extra.line, format!("Over {MAX_MOVES} moves; the rest are left out."));
        }

        let paths = tables(&sources, &moves);
        let mut elements: Vec<Element> = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            elements.push(element(source, &moves[index], &paths, &mut issues));
        }
        let link = |id: &str| at.get(id).copied().filter(|i| !spec.repeats.iter().any(|r| r.source == sources[*i].id));
        for (index, source) in sources.iter().enumerate() {
            if let Some(on) = &source.on {
                match link(on) {
                    Some(parent) if parent != index => elements[index].parent = Some(parent),
                    _ => issues.error(source.line, format!("\"{}\" cannot be placed on \"{on}\". fix: name one element that is drawn once.", source.id)),
                }
            }
            if let Shape::Limb { reach, .. } = &source.shape {
                elements[index].reach = match reach {
                    ReachFor::Point(p) => Some(Reach::Point(*p)),
                    ReachFor::Element(id) => {
                        let found = link(id).filter(|i| *i != index).map(Reach::Element);
                        if found.is_none() {
                            issues.error(source.line, format!("\"{}\" reaches for \"{id}\", which is not one drawn element. fix: reach:ID or reach:X,Y.", source.id));
                        }
                        found
                    }
                };
            }
        }
        for index in 0..elements.len() {
            let mut seen = index;
            for _ in 0..elements.len() {
                let Some(next) = elements[seen].parent else { break };
                seen = next;
                if seen == index {
                    issues.error(elements[index].line, format!("\"{}\" is placed on itself in a circle.", elements[index].id));
                    elements[index].parent = None;
                    break;
                }
            }
        }
        let elements = fan_out(elements, spec, &at, &mut issues);

        let last = elements
            .iter()
            .flat_map(|e| e.tracks.iter().flat_map(|t| &t.spans).map(|s| s.end + e.delay))
            .fold(0.0, f64::max);
        let asked = spec.secs.unwrap_or(if last > 0.0 { last + TAIL_SECS } else { 1.0 });
        let secs = asked.max(last).clamp(0.1, MAX_SECS);
        if last > MAX_SECS {
            issues.warn(0, format!("The motion runs {last:.1}s; it stops at {MAX_SECS:.0}s. fix: shorten it or split it."));
        }
        let steps = steps(spec, &elements, secs, &mut issues);
        (Self { view: spec.view, secs, looped: spec.looped, steps, elements }, issues.0)
    }
}

/// The arc-length table of every path something rides.
fn tables(sources: &[&ElementSpec], moves: &[Vec<&MoveSpec>]) -> BTreeMap<String, Result<Arc<PathTable>, &'static str>> {
    sources
        .iter()
        .zip(moves)
        .filter_map(|(source, moves)| {
            let Shape::Path(path) = &source.shape else { return None };
            let shifts = |m: &&&MoveSpec| matches!(m.property, prop::POS | prop::X | prop::Y | prop::ROTATE | prop::SCALE);
            let table = if source.on.is_some() || moves.iter().any(|m| shifts(&m)) {
                Err("moves itself")
            } else {
                PathTable::new(path).map(Arc::new).ok_or("has no length")
            };
            Some((source.id.clone(), table))
        })
        .collect()
}

fn element(
    source: &ElementSpec,
    moves: &[&MoveSpec],
    paths: &BTreeMap<String, Result<Arc<PathTable>, &'static str>>,
    issues: &mut Issues,
) -> Element {
    let mut rest: Vec<Value> = (0..PROPERTY_COUNT).map(|i| source.shape.resting(i)).collect();
    let (mut data, mut half) = (String::new(), [0.0; 2]);
    let mut shape = source.shape.clone();
    if let Shape::Path(path) = &source.shape {
        if path.segments().nth(MAX_SEGMENTS).is_some() {
            issues.warn(source.line, format!("\"{}\" has over {MAX_SEGMENTS} segments; only the first are followed.", source.id));
        }
        let (local, centre) = centred(path);
        let size = path.bounding_box();
        (data, half) = (svg_data(&local), [size.width() * 0.5, size.height() * 0.5]);
        rest[prop::POS] = Value::Vec2(centre);
        shape = Shape::Path(local);
    }
    for (index, value) in &source.set {
        if source.shape.takes(*index) {
            rest[*index] = PROPERTIES[*index].clamp(*value);
        } else {
            issues.warn(source.line, format!("A {} has no {}.", source.shape.name(), PROPERTIES[*index].name));
        }
    }
    let [x, y] = rest[prop::POS].point();
    rest[prop::X] = Value::Scalar(x);
    rest[prop::Y] = Value::Scalar(y);

    let axis = moves.iter().find(|m| matches!(m.property, prop::X | prop::Y));
    if let (Some(axis), true) = (axis, moves.iter().any(|m| m.property == prop::POS)) {
        issues.error(axis.line, format!("\"{}\" moves by pos and by x or y at once. fix: use one of them.", source.id));
    }

    let mut tracks: Vec<Track> = rest.into_iter().map(Track::still).collect();
    let mut ordered: Vec<&MoveSpec> = moves.to_vec();
    ordered.sort_by(|a, b| a.start.total_cmp(&b.start));
    for m in ordered {
        let property = &PROPERTIES[m.property];
        let track = &mut tracks[m.property];
        let (held, busy_until) = track.spans.last().map_or((track.rest, f64::NEG_INFINITY), |s| (s.to, s.end));
        if m.start < busy_until - 1e-6 {
            issues.error(
                m.line,
                format!(
                    "\"{}\" is still moving its {} until {busy_until}s when this starts at {}s. fix: start at {busy_until} or later.",
                    source.id, property.name, m.start
                ),
            );
            continue;
        }
        let route = match &m.along {
            None => None,
            Some(along) => match paths.get(&along.path) {
                Some(Ok(table)) => Some(Route { table: table.clone(), from: along.from, to: along.to, heading: along.heading }),
                Some(Err(why)) => {
                    issues.error(m.line, format!("\"{}\" {why}, so nothing can ride it.", along.path));
                    continue;
                }
                None => {
                    issues.error(m.line, format!("No path is called \"{}\". fix: draw it first: path {0} 40,200 160,80 320,140.", along.path));
                    continue;
                }
            },
        };
        let (from, to) = match &route {
            Some(r) => (Value::Vec2(r.table.point(r.from)), Value::Vec2(r.table.point(r.to))),
            None => (m.from.map_or(held, |v| property.clamp(v)), property.clamp(m.to)),
        };
        track.spans.push(Span { start: m.start, end: m.end, from, to, ease: m.ease, route });
    }
    Element {
        id: source.id.clone(),
        source: source.id.clone(),
        line: source.line,
        shape,
        tracks: tracks.into(),
        delay: 0.0,
        offset: [0.0; 2],
        facing: 0.0,
        parent: None,
        reach: None,
        data,
        half,
    }
}

/// Replaces each repeated element by its copies, where it stood in the drawing order.
fn fan_out(elements: Vec<Element>, spec: &SceneSpec, at: &BTreeMap<&str, usize>, issues: &mut Issues) -> Vec<Element> {
    let mut by_source: BTreeMap<usize, &RepeatSpec> = BTreeMap::new();
    for repeat in &spec.repeats {
        match at.get(repeat.source.as_str()) {
            Some(index) if !by_source.contains_key(index) && !at.contains_key(repeat.id.as_str()) => {
                by_source.insert(*index, repeat);
            }
            Some(_) => issues.error(repeat.line, format!("\"{}\" cannot repeat \"{}\" again. fix: give each repeat its own name and its own source.", repeat.id, repeat.source)),
            None => issues.error(repeat.line, format!("Nothing is called \"{}\" to repeat. fix: draw it first.", repeat.source)),
        }
    }
    let mut out: Vec<Element> = Vec::new();
    let mut moved_to: Vec<usize> = Vec::with_capacity(elements.len());
    for (index, element) in elements.into_iter().enumerate() {
        moved_to.push(out.len());
        let Some(repeat) = by_source.get(&index) else {
            out.push(element);
            continue;
        };
        let room = MAX_ELEMENTS.saturating_sub(out.len());
        let count = repeat.count.clamp(1, room.max(1));
        if count < repeat.count {
            issues.warn(repeat.line, format!("\"{}\" shows {count} of {} copies.", repeat.id, repeat.count));
        }
        for copy in 0..count {
            let (offset, facing) = repeat.layout.place(copy, count);
            out.push(Element {
                id: format!("{}.{copy}", repeat.id),
                delay: repeat.stagger * copy as f64,
                offset,
                facing: if repeat.face { facing } else { 0.0 },
                ..element.clone()
            });
        }
    }
    for element in &mut out {
        element.parent = element.parent.map(|i| moved_to[i]);
        if let Some(Reach::Element(i)) = element.reach {
            element.reach = Some(Reach::Element(moved_to[i]));
        }
    }
    out
}

/// The author's steps, or one for each time something new starts to move.
fn steps(spec: &SceneSpec, elements: &[Element], secs: f64, issues: &mut Issues) -> Vec<Step> {
    let mut marks: Vec<(f64, String)> = spec.steps.iter().filter(|(t, _)| *t < secs).cloned().collect();
    marks.sort_by(|a, b| a.0.total_cmp(&b.0));
    marks.dedup_by(|b, a| b.0 - a.0 < 0.05);
    if marks.len() > MAX_STEPS {
        issues.warn(0, format!("Only the first {MAX_STEPS} steps are kept. fix: name fewer moments."));
        marks.truncate(MAX_STEPS);
    }
    if marks.is_empty() {
        let mut starts: Vec<f64> =
            elements.iter().filter(|e| e.delay == 0.0).flat_map(|e| e.tracks.iter().flat_map(|t| &t.spans)).map(|s| s.start).collect();
        starts.sort_by(f64::total_cmp);
        for start in starts.into_iter().filter(|t| *t < secs - 0.05) {
            if marks.last().is_none_or(|(last, _)| start - last >= STEP_GAP) && marks.len() < MAX_STEPS {
                marks.push((start, String::new()));
            }
        }
    }
    if marks.first().is_none_or(|(t, _)| *t > STEP_GAP) {
        marks.insert(0, (0.0, String::new()));
    }
    let ends: Vec<f64> = marks.iter().skip(1).map(|(t, _)| *t).chain([secs]).collect();
    marks.into_iter().zip(ends).map(|((at, label), end)| Step { at, rest: (end - 1e-3).max(at), label }).collect()
}
