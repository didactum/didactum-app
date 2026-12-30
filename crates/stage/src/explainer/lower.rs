//! A parsed explainer as a motion scene: sizes from the words and places from
//! `render::motion::auto`; `animate` then plays one beat after another.
use std::collections::BTreeMap;

use render::motion::auto::presets;
use render::motion::eval::text_width;
use render::motion::tracks::prop;
use render::motion::{
    facet_element, project_scene, solve, Anchor, Easing, ElementSpec, Item, Model, MoveSpec, Paint, Prim3D, Rect,
    SceneSpec, Shape, Swatch, Value, Zone,
};

use super::animate::animate;
use super::links::route;
use super::script::{Act, Diagnostic, NodeKind, Script};
use super::text::{plain_math, wrap};

pub const VIEW: [f64; 2] = [640.0, 360.0];
const MARGIN: f64 = 16.0;
const SIZE: f64 = 18.0;
const TITLE_SIZE: f64 = 24.0;
const CAPTION_SIZE: f64 = 16.0;
const LINK_SIZE: f64 = 14.0;
/// Text smaller than this in view units cannot be read in the lesson pane.
const LEAST_SIZE: f64 = 14.0;

/// The elements of one thing, with the opacity each rests at once shown.
#[derive(Default, Clone)]
pub(super) struct Parts {
    /// Boxes, circles, lines and facets.
    pub body: Vec<(String, f64)>,
    /// Words, one list per wording.
    pub words: Vec<Vec<String>>,
    pub wording: usize,
}

impl Parts {
    pub fn visible(&self) -> Vec<(String, f64)> {
        let words = self.words.get(self.wording).into_iter().flatten().map(|id| (id.clone(), 1.0));
        self.body.iter().cloned().chain(words).collect()
    }
}

pub(super) struct Builder {
    pub spec: SceneSpec,
    /// When each property of each element is next free.
    busy: BTreeMap<(String, usize), f64>,
}

impl Builder {
    fn element(&mut self, line: u32, id: String, shape: Shape, set: Vec<(usize, Value)>) -> String {
        self.spec.elements.push(ElementSpec { line, id: id.clone(), shape, set, on: None });
        id
    }

    /// Moves a property, waiting until its last move is over.
    #[allow(clippy::too_many_arguments)]
    pub fn mv(&mut self, line: u32, id: &str, row: usize, start: f64, secs: f64, from: Value, to: Value, ease: Easing) -> f64 {
        let free = self.busy.entry((id.to_string(), row)).or_insert(0.0);
        let start = start.max(*free);
        let end = start + secs;
        *free = end;
        self.spec.moves.push(MoveSpec { line, target: id.to_string(), property: row, start, end, from: Some(from), to, ease, along: None });
        end
    }

    pub fn fade(&mut self, line: u32, id: &str, start: f64, secs: f64, from: f64, to: f64) {
        self.mv(line, id, prop::OPACITY, start, secs, Value::Opacity(from), Value::Opacity(to), presets::ENTER);
    }

    /// There and back again.
    #[allow(clippy::too_many_arguments)]
    pub fn pulse(&mut self, line: u32, id: &str, row: usize, start: f64, secs: f64, rest: Value, peak: Value) {
        let mid = self.mv(line, id, row, start, secs * 0.4, rest, peak, presets::SETTLE);
        self.mv(line, id, row, mid + secs * 0.2, secs * 0.4, peak, rest, presets::SETTLE);
    }

    #[allow(clippy::too_many_arguments)]
    fn words(&mut self, line: u32, key: &str, text: &[String], at: [f64; 2], size: f64, ink: &str, anchor: Anchor) -> Vec<String> {
        let lead = size * 1.22;
        text.iter()
            .enumerate()
            .map(|(k, row)| {
                let y = at[1] + (k as f64 - (text.len() as f64 - 1.0) * 0.5) * lead;
                let at = Value::Vec2([at[0], y]);
                let set = vec![(prop::POS, at), (prop::SIZE, Value::Scalar(size)), (prop::FILL, token(ink)), CLEAR];
                self.element(line, format!("{key}.{k}"), Shape::Text { text: row.clone(), anchor }, set)
            })
            .collect()
    }
}

/// Everything starts unseen and only its own beat brings it in, so what no beat reaches (the
/// new words for something already hidden) never shows.
const CLEAR: (usize, Value) = (prop::OPACITY, Value::Opacity(0.0));

fn token(name: &str) -> Value {
    Value::Color(Paint::flat(Swatch::parse(name).unwrap_or(Swatch::FG)))
}

fn widest(lines: &[String], size: f64) -> f64 {
    lines.iter().map(|l| text_width(l) * size).fold(0.0, f64::max)
}

/// A thing's words, in every wording it takes, wrapped.
fn wordings(script: &Script, index: usize) -> Vec<Vec<String>> {
    let node = &script.nodes[index];
    let relabels = script.beats.iter().flatten().filter_map(|(_, act)| match act {
        Act::Relabel(i, to) if *i == index => Some(to.as_str()),
        _ => None,
    });
    std::iter::once(node.label.as_str())
        .chain(relabels)
        .map(|label| match node.kind {
            NodeKind::Equation => Some(plain_math(label)).filter(|s| !s.is_empty()).into_iter().collect(),
            NodeKind::Text => wrap(label, 30),
            _ => wrap(label, 18),
        })
        .collect()
}

/// The natural size of a flat thing that holds `words`.
fn natural(kind: &NodeKind, words: &[Vec<String>]) -> [f64; 2] {
    let lines = words.iter().map(Vec::len).max().unwrap_or(0).max(1) as f64;
    let wide = |size: f64| words.iter().map(|w| widest(w, size)).fold(0.0, f64::max);
    match kind {
        NodeKind::Badge => [(wide(16.0) + 28.0).max(56.0), lines * 19.5 + 12.0],
        NodeKind::Circle => [(wide(16.0) + 22.0).max(lines * 19.5 + 24.0).max(60.0); 2],
        NodeKind::Text => [wide(SIZE) + 8.0, lines * SIZE * 1.22 + 4.0],
        NodeKind::Equation => [wide(22.0) + 16.0, 36.0],
        NodeKind::Arrow => [(wide(LINK_SIZE) + 16.0).max(110.0), 44.0],
        NodeKind::Box | NodeKind::Solid(_) => [(wide(SIZE) + 30.0).max(84.0), lines * SIZE * 1.22 + 24.0],
    }
}

struct Laid {
    /// One per node; 3D things share their zone's viewport.
    rects: Vec<Rect>,
    title: Option<Rect>,
    scale: f64,
    caption_top: f64,
    captions: Vec<Vec<String>>,
}

fn lay_out(script: &Script) -> Laid {
    let captions: Vec<Vec<String>> = script
        .beats
        .iter()
        .flatten()
        .filter_map(|(_, act)| match act {
            Act::Narrate(text) => Some(wrap(text, 62)),
            _ => None,
        })
        .collect();
    let rows = captions.iter().map(Vec::len).max().unwrap_or(0);
    let cap_h = if rows == 0 { 0.0 } else { rows as f64 * CAPTION_SIZE * 1.22 + 10.0 };

    let mut items: Vec<Item> = Vec::new();
    if let Some(title) = &script.title {
        items.push(Item { zone: Zone::Title, size: [text_width(title) * TITLE_SIZE + 8.0, TITLE_SIZE * 1.3] });
    }
    let mut views: BTreeMap<u8, usize> = BTreeMap::new();
    let slots: Vec<usize> = script
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            if matches!(node.kind, NodeKind::Solid(_)) {
                return *views.entry(node.zone as u8).or_insert_with(|| {
                    items.push(Item { zone: node.zone, size: [280.0, 230.0] });
                    items.len() - 1
                });
            }
            items.push(Item { zone: node.zone, size: natural(&node.kind, &wordings(script, i)) });
            items.len() - 1
        })
        .collect();
    let labels = script.links.iter().map(|l| text_width(&l.label) * LINK_SIZE).fold(0.0, f64::max);
    // Across, room for a connection's words; down, only room for its arrow.
    let gap = if script.links.is_empty() { [24.0, 20.0] } else { [(labels + 16.0).clamp(46.0, 130.0), 38.0] };
    let room = [VIEW[0], VIEW[1] - cap_h];
    let solved = solve(room, MARGIN, gap, script.flow, &items);
    Laid {
        rects: slots.iter().map(|s| solved.rects[*s]).collect(),
        title: script.title.as_ref().map(|_| solved.rects[0]),
        scale: solved.scale,
        caption_top: room[1] - MARGIN * 0.5,
        captions,
    }
}

/// Draws one flat thing into its box.
fn draw(builder: &mut Builder, script: &Script, index: usize, rect: Rect, s: f64) -> Parts {
    let node = &script.nodes[index];
    let (line, key, at) = (node.line, format!("n{index}"), rect.center());
    let scalar = Value::Scalar;
    let mut parts = Parts::default();
    let boxed = |corner: f64, fill: &str, stroke: &str| {
        let set = vec![
            (prop::POS, Value::Vec2(at)),
            (prop::W, scalar(rect.w)),
            (prop::H, scalar(rect.h)),
            (prop::FILL, token(fill)),
            (prop::STROKE, token(stroke)),
            (prop::WEIGHT, scalar(1.5)),
        ];
        (Shape::Rect { corner }, set)
    };
    let (size, ink) = match node.kind {
        NodeKind::Badge => (16.0, "on-accent"),
        NodeKind::Circle => (16.0, "fg"),
        NodeKind::Equation => (22.0, "fg"),
        NodeKind::Arrow => (LINK_SIZE, "muted"),
        _ => (SIZE, "fg"),
    };
    let body = match node.kind {
        NodeKind::Box => Some(boxed(8.0 * s, "surface", "line")),
        NodeKind::Badge => Some(boxed(rect.h * 0.5, "accent", "accent")),
        NodeKind::Circle => {
            let set = vec![
                (prop::POS, Value::Vec2(at)),
                (prop::R, scalar(rect.w * 0.5)),
                (prop::FILL, token("surface")),
                (prop::STROKE, token("accent")),
                (prop::WEIGHT, scalar(2.0)),
            ];
            Some((Shape::Circle, set))
        }
        NodeKind::Arrow => {
            let y = rect.y + rect.h * 0.72;
            let set = vec![(prop::POS, Value::Vec2([rect.x, y])), (prop::END, Value::Vec2([rect.x + rect.w, y]))];
            Some((Shape::Line { arrow: true }, set))
        }
        _ => None,
    };
    if let Some((shape, mut set)) = body {
        set.push(CLEAR);
        parts.body.push((builder.element(line, format!("{key}.s"), shape, set), 1.0));
    }
    let text_at = if node.kind == NodeKind::Arrow { [at[0], rect.y + rect.h * 0.28] } else { at };
    for (v, wording) in wordings(script, index).iter().enumerate() {
        let ids = builder.words(line, &format!("{key}.w{v}"), wording, text_at, size * s, ink, Anchor::Middle);
        parts.words.push(ids);
    }
    parts
}

/// Draws each zone's 3D things as one view through one camera.
fn draw_solids(builder: &mut Builder, script: &Script, laid: &Laid, parts: &mut [Parts]) {
    let mut zones: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
    for (i, node) in script.nodes.iter().enumerate() {
        if matches!(node.kind, NodeKind::Solid(_)) {
            zones.entry(node.zone as u8).or_default().push(i);
        }
    }
    for members in zones.values() {
        let mut models: Vec<Model> = members
            .iter()
            .filter_map(|&i| {
                let node = &script.nodes[i];
                let NodeKind::Solid(prim) = &node.kind else { return None };
                Some(Model { prim: prim.clone(), label: Some(node.label.clone()) })
            })
            .collect();
        // Axes with no length of their own reach just past what stands on them.
        let span = models
            .iter()
            .map(|m| match &m.prim {
                Prim3D::Vector3D { from, to } => from.abs().max(to.abs()).max_element(),
                Prim3D::Sphere3D { center, radius } => center.abs().max_element() + radius,
                Prim3D::Cone3D { base: from, apex: to, radius } | Prim3D::Cylinder3D { from, to, radius } => {
                    from.abs().max(to.abs()).max_element() + radius
                }
                Prim3D::Plane3D { center, half, .. } => center.abs().max_element() + half,
                Prim3D::Grid3D { half, .. } => *half,
                Prim3D::ParametricCurve3D { points } | Prim3D::ParametricSurface3D { points, .. } => {
                    points.iter().map(|p| p.abs().max_element()).fold(0.0, f64::max)
                }
                _ => 1.0,
            })
            .fold(1.0, f64::max);
        for model in &mut models {
            if let Prim3D::Axes3D { len } = &mut model.prim {
                if *len <= 0.0 {
                    *len = span * 1.2;
                }
            }
        }
        for (k, facet) in project_scene(&models, script.camera, laid.rects[members[0]]).iter().enumerate() {
            let node = members[facet.owner];
            let Some((mut element, rest)) = facet_element(facet, format!("n{node}.f{k}"), script.nodes[node].line) else {
                continue;
            };
            element.line = script.nodes[node].line;
            element.set.push(CLEAR);
            let id = element.id.clone();
            builder.spec.elements.push(element);
            parts[node].body.push((id, rest));
        }
    }
}

pub(super) struct Wire {
    pub parts: Vec<String>,
}

/// Lowers a parsed script. `None` when there is nothing to show.
pub fn lower(script: &Script) -> Option<(SceneSpec, Vec<Diagnostic>)> {
    let mut notes = Vec::new();
    let laid = lay_out(script);
    if script.nodes.is_empty() && script.title.is_none() && laid.captions.is_empty() {
        return None;
    }
    let s = laid.scale;
    if SIZE * s < LEAST_SIZE {
        notes.push(Diagnostic { line: 0, message: "Too much for one picture, so words are small. Split it into two scenes.".into() });
    }
    let mut builder = Builder { spec: SceneSpec { view: VIEW, ..SceneSpec::default() }, busy: BTreeMap::new() };

    // Links go under the things they join.
    let mut taken: Vec<Rect> = Vec::new();
    let wires: Vec<Wire> = script
        .links
        .iter()
        .enumerate()
        .map(|(i, link)| {
            let others: Vec<Rect> =
                (0..script.nodes.len()).filter(|n| *n != link.from && *n != link.to).map(|n| laid.rects[n]).collect();
            let words = (!link.label.is_empty()).then(|| (link.label.as_str(), (LINK_SIZE * s).max(LEAST_SIZE)));
            let path = route(laid.rects[link.from], laid.rects[link.to], &others, &mut taken, words, VIEW);
            let mut parts = Vec::new();
            for (k, (shape, mut set)) in path.shapes.iter().cloned().enumerate() {
                // The stroke draws itself on, so it waits undrawn; its head fades in.
                set.push(if k == 0 { (prop::DRAW, Value::Scalar(0.0)) } else { CLEAR });
                parts.push(builder.element(link.line, format!("l{i}.{k}"), shape, set));
            }
            if let (Some((text, size)), Some(at)) = (words, path.label_at) {
                let ids = builder.words(link.line, &format!("l{i}.w"), &[text.to_string()], at, size, "muted", Anchor::Middle);
                parts.extend(ids);
            }
            Wire { parts }
        })
        .collect();

    let mut parts: Vec<Parts> = (0..script.nodes.len())
        .map(|i| match script.nodes[i].kind {
            NodeKind::Solid(_) => Parts::default(),
            _ => draw(&mut builder, script, i, laid.rects[i], s),
        })
        .collect();
    draw_solids(&mut builder, script, &laid, &mut parts);

    let title = script.title.as_ref().zip(laid.title).map(|(text, rect)| {
        builder.words(0, "title", std::slice::from_ref(text), rect.center(), TITLE_SIZE * s, "fg", Anchor::Middle)
    });
    let captions: Vec<Vec<String>> = laid
        .captions
        .iter()
        .enumerate()
        .map(|(i, rows)| {
            let h = rows.len() as f64 * CAPTION_SIZE * 1.22;
            let at = [VIEW[0] * 0.5, laid.caption_top + h * 0.5];
            builder.words(0, &format!("say{i}"), rows, at, CAPTION_SIZE, "muted", Anchor::Middle)
        })
        .collect();

    animate(&mut builder, script, &mut parts, &wires, title, &captions, &mut notes);
    Some((builder.spec, notes))
}
