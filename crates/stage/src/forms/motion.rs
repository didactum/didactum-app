//! Animated explainers: shapes, keyframed moves, paths to ride and limbs that reach, compiled by
//! `render::motion` and watched by `render::eyes_temporal` before a learner sees them.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use crate::script::{option, words};
use render::motion::path::{through, MAX_SEGMENTS};
use render::motion::{
    bake, property_index, Along, Anchor, Easing, ElementSpec, Kind, Layout, MoveSpec, ReachFor, RepeatSpec, Scene,
    SceneSpec, Shape, Value, MAX_SECS, PROPERTIES,
};

const MAX_TEXT_CHARS: usize = 120;
const MAX_PATH_DATA: usize = 4000;
const MAX_SWINGS: usize = 24;
const EASES: &str = "linear, easeIn, easeOut, easeInOut, cubicBezier(x1,y1,x2,y2) or spring(stiffness,damping)";

crate::form!(
    Motion,
    FormCard {
        id: "motion",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Animate how something happens in named steps the learner can play, scrub and replay.",
        keywords: &[
            "motion", "animate", "animated", "animation", "explainer", "trajectory", "projectile", "fall", "orbit",
            "pendulum", "process", "cycle", "mechanism", "journey", "timeline",
        ],
        syntax_hint: "view W H · step T \"NAME\" · circle|rect|text|line|arrow|path|limb ID X,Y.. r: w: h: fill:TOKEN|#HEX on:ID · anim ID pos|x|y|scale|rotate|opacity|draw|fill T0..T1 [A->]B ease:E swing:N · along ID PATH T0..T1 · repeat ID SRC count: layout:ring|grid|row|spiral stagger: · limb bones:A,B reach:ID",
        example: "step 0 \"Let go\"\nstep 2 \"Land\"\nline floor 40,232 440,232 color:muted\ncircle ball 90,50 r:14\ntext law 300,90 \"Speed grows with time\" size:20\nanim ball y 0.6..2 218 ease:easeIn\nanim law opacity 2..2.6 0->1",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut reader = Reader { spec: SceneSpec::default(), ir };
        for (n, raw) in block.lines() {
            reader.line(n, raw);
        }
        let Reader { spec, ir } = reader;
        if spec.elements.is_empty() {
            return;
        }
        let (scene, issues) = Scene::compile(&spec);
        for issue in issues {
            if issue.broken {
                ir.error(issue.line, issue.message);
            } else {
                ir.warn(issue.line, issue.message);
            }
        }
        for finding in render::eyes_temporal::review(&scene) {
            if finding.code.is_broken() {
                ir.error(finding.line, finding.message);
            } else {
                ir.warn(finding.line, finding.message);
            }
        }
        if let Ok(json) = serde_json::to_value(bake(&scene)) {
            ir.push(Op::Embed { id: ir.id("motion"), tag: KitTag::DidactumMotion, json });
        }
    }
);

struct Reader<'a> {
    spec: SceneSpec,
    ir: &'a mut Ir,
}

fn number(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn point(raw: &str) -> Option<[f64; 2]> {
    match Kind::Vec2.parse(raw)? {
        Value::Vec2(p) => Some(p.map(|v| v.clamp(-4000.0, 4000.0))),
        _ => None,
    }
}

fn moment(raw: &str) -> Option<f64> {
    number(raw.trim().trim_end_matches('s')).map(|t| t.clamp(0.0, MAX_SECS))
}

/// `0.5..2`, or one moment for a cut.
fn times(raw: &str) -> Option<(f64, f64)> {
    match raw.split_once("..") {
        Some((a, b)) => Some((moment(a)?, moment(b)?)).filter(|(a, b)| b >= a),
        None => moment(raw).map(|t| (t, t)),
    }
}

fn is_on(raw: &str) -> bool {
    matches!(raw, "on" | "true" | "yes" | "1")
}

/// Closes the gaps a model leaves inside one value: `0 -> 1`, `40, 200`, `spring(120, 14)`.
/// Quoted words are left as they are.
fn tighten(line: &str) -> String {
    let line = line.replace('→', "->");
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let (mut quoted, mut depth) = (false, 0usize);
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && !quoted => {
                let next = chars[i..].iter().position(|c| !c.is_whitespace()).map(|k| i + k);
                let glued_after = next.is_some_and(|k| chars[k] == ',' || chars[k..].starts_with(&['-', '>']) || chars[k..].starts_with(&['.', '.']));
                if depth > 0 || glued_after || out.ends_with(',') || out.ends_with("->") || out.ends_with("..") {
                    continue;
                }
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

impl Reader<'_> {
    fn line(&mut self, n: u32, raw: &str) {
        let toks = words(&tighten(raw));
        let verb = toks.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        match verb.as_str() {
            "view" => match (toks.get(1).and_then(|v| number(v)), toks.get(2).and_then(|v| number(v))) {
                (Some(w), Some(h)) => self.spec.view = [w.clamp(160.0, 1600.0), h.clamp(120.0, 1200.0)],
                _ => self.ir.error(n, "view needs a width and a height: view 480 270."),
            },
            "duration" | "secs" => match toks.get(1).and_then(|v| moment(v)) {
                Some(t) => self.spec.secs = Some(t),
                None => self.ir.error(n, "duration needs seconds: duration 6."),
            },
            "loop" => self.spec.looped = toks.get(1).is_none_or(|v| is_on(v)),
            "step" => {
                let at = toks.iter().skip(1).find_map(|t| moment(t));
                let label = toks.iter().skip(1).find(|t| moment(t).is_none());
                match at {
                    Some(t) => self.spec.steps.push((t, label.map(|l| clip(l, 48)).unwrap_or_default())),
                    None => self.ir.error(n, "step needs a time: step 2 \"Land\"."),
                }
            }
            "circle" | "dot" | "rect" | "box" | "text" | "label" | "line" | "arrow" | "path" | "limb" => self.element(n, &verb, &toks),
            "anim" => self.anim(n, &toks),
            "along" => self.along(n, &toks),
            "repeat" => self.repeat(n, &toks),
            _ => self.ir.warn(n, format!("Skipped \"{raw}\".")),
        }
    }

    fn element(&mut self, n: u32, verb: &str, toks: &[String]) {
        let Some(id) = toks.get(1).filter(|id| point(id).is_none()) else {
            return self.ir.error(n, format!("{verb} needs a name first: {verb} ID X,Y."));
        };
        let rest = &toks[2..];
        let points: Vec<[f64; 2]> = rest.iter().filter_map(|t| point(t)).take(MAX_SEGMENTS).collect();
        let bare: Vec<&String> = rest.iter().filter(|t| point(t).is_none() && !is_option(t)).collect();
        let mut place = points.first().copied();
        let mut end = None;
        let shape = match verb {
            "circle" | "dot" => Shape::Circle,
            "rect" | "box" => Shape::Rect { corner: option(rest, "corner").and_then(number).unwrap_or(4.0).clamp(0.0, 400.0) },
            "text" | "label" => {
                let Some(said) = bare.first() else {
                    return self.ir.error(n, "text needs its words in quotes: text ID X,Y \"words\".");
                };
                let anchor = match option(rest, "anchor") {
                    Some("start" | "left") => Anchor::Start,
                    Some("end" | "right") => Anchor::End,
                    _ => Anchor::Middle,
                };
                Shape::Text { text: clip(said, MAX_TEXT_CHARS), anchor }
            }
            "line" | "arrow" => {
                end = points.get(1).copied();
                if end.is_none() {
                    return self.ir.error(n, format!("{verb} needs two ends: {verb} {id} 40,200 440,200."));
                }
                Shape::Line { arrow: verb == "arrow" }
            }
            "path" => {
                place = None;
                let path = match option(rest, "d") {
                    Some(d) if d.len() <= MAX_PATH_DATA => render::motion::path::from_svg(d),
                    Some(_) => None,
                    None => Some(through(&points, option(rest, "curve") != Some("off"), option(rest, "close").is_some_and(is_on))),
                };
                match path.filter(|p| p.segments().next().is_some()) {
                    Some(path) => Shape::Path(path),
                    None => return self.ir.error(n, format!("path needs two points or more: path {id} 40,200 160,80 320,140.")),
                }
            }
            _ => {
                let bones = option(rest, "bones").and_then(point).filter(|b| b.iter().all(|v| *v > 0.0));
                let reach = option(rest, "reach").map(|r| point(r).map_or_else(|| ReachFor::Element(r.to_string()), ReachFor::Point));
                let (Some(bones), Some(reach)) = (bones, reach) else {
                    return self.ir.error(n, format!("limb needs bones and a reach: limb {id} 100,60 bones:80,70 reach:ball."));
                };
                Shape::Limb { bones, reach, pole: option(rest, "pole").and_then(point) }
            }
        };

        let row = |name: &str| property_index(name).expect("a registry row");
        let mut set: Vec<(usize, Value)> = Vec::new();
        for tok in rest.iter().filter(|t| is_option(t)) {
            let (key, raw) = tok.split_once(':').unwrap_or((tok, ""));
            match key {
                "corner" | "anchor" | "d" | "curve" | "close" | "bones" | "reach" | "pole" | "on" => {}
                "x" | "y" => {
                    if let Some(v) = number(raw) {
                        place.get_or_insert([0.0; 2])[usize::from(key == "y")] = v;
                    }
                }
                _ => match shape.property(key).map(|at| (at, PROPERTIES[at].kind.parse(raw))) {
                    Some((at, Some(value))) => set.push((at, value)),
                    Some((at, None)) => {
                        let kind = PROPERTIES[at].kind;
                        let hint = if kind == Kind::Color { "fg, muted, accent, good, bad, line, surface, none or #hex" } else { kind.example() };
                        self.ir.warn(n, format!("{key}:{raw} was left out. fix: {key}:{hint}."));
                    }
                    None => self.ir.warn(n, format!("A {verb} takes no {key}.")),
                },
            }
        }
        let on = option(rest, "on").map(str::to_string);
        match place {
            Some(p) => set.push((row("pos"), Value::Vec2(p))),
            None if on.is_some() || verb == "path" => {}
            None => return self.ir.error(n, format!("{verb} {id} needs a place: {verb} {id} 240,135.")),
        }
        set.extend(end.map(|p| (row("end"), Value::Vec2(p))));
        self.spec.elements.push(ElementSpec { line: n, id: id.clone(), shape, set, on });
    }

    fn ease(&mut self, n: u32, toks: &[String], usual: Easing) -> Easing {
        let Some(raw) = option(toks, "ease") else { return usual };
        Easing::parse(raw).unwrap_or_else(|| {
            self.ir.warn(n, format!("No ease is called \"{raw}\". fix: {EASES}."));
            usual
        })
    }

    fn anim(&mut self, n: u32, toks: &[String]) {
        let (Some(target), Some(word), Some(when), Some(raw)) = (toks.get(1), toks.get(2), toks.get(3).and_then(|t| times(t)), toks.get(4)) else {
            return self.ir.error(n, "anim needs a name, a property, times and a value: anim ball pos 0..2 300,200.");
        };
        let source = self.spec.repeats.iter().find(|r| r.id == *target).map_or(target, |r| &r.source);
        let shape = self.spec.elements.iter().find(|e| e.id == *source).map(|e| &e.shape);
        let Some(property) = shape.map_or_else(|| property_index(word), |s| s.property(word)) else {
            let known: Vec<&str> = PROPERTIES.iter().map(|p| p.name).collect();
            return self.ir.error(n, format!("Nothing has a \"{word}\" to move. fix: use one of {}.", known.join(", ")));
        };
        let kind = PROPERTIES[property].kind;
        let (from, to) = raw.split_once("->").map_or((None, raw.as_str()), |(a, b)| (Some(a), b));
        let (Some(to), true) = (kind.parse(to), from.is_none_or(|a| kind.parse(a).is_some())) else {
            return self.ir.error(n, format!("\"{raw}\" is not a value for {}. fix: write it like {}.", PROPERTIES[property].name, kind.example()));
        };
        let from = from.and_then(|a| kind.parse(a));
        let ease = self.ease(n, toks, Easing::default());
        let (start, end) = when;
        let mut push = |start: f64, end: f64, from: Option<Value>, to: Value| {
            self.spec.moves.push(MoveSpec { line: n, target: target.clone(), property, start, end, from, to, ease, along: None });
        };
        let swings = option(toks, "swing").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).clamp(1, MAX_SWINGS);
        match (swings, from) {
            (1, _) => push(start, end, from, to),
            (_, None) => self.ir.error(n, format!("swing goes back and forth between two values. fix: anim {target} {word} {start}..{end} -30->30 swing:{swings}.")),
            (_, Some(from)) => {
                let at = |i: usize| start + (end - start) * i as f64 / swings as f64;
                for i in 0..swings {
                    let (a, b) = if i % 2 == 0 { (from, to) } else { (to, from) };
                    push(at(i), at(i + 1), Some(a), b);
                }
            }
        }
    }

    fn along(&mut self, n: u32, toks: &[String]) {
        let (Some(target), Some(path), Some((start, end))) = (toks.get(1), toks.get(2), toks.get(3).and_then(|t| times(t))) else {
            return self.ir.error(n, "along needs a name, a path and times: along ball hill 1..4.");
        };
        let share = |raw: &str| number(raw).map(|v| v.clamp(0.0, 1.0));
        let (from, to) = match toks.get(4).filter(|t| !is_option(t)) {
            None => (0.0, 1.0),
            Some(raw) => match raw.split_once("->").and_then(|(a, b)| Some((share(a)?, share(b)?))) {
                Some(pair) => pair,
                None => return self.ir.error(n, format!("\"{raw}\" is not a part of the path. fix: 0->1 is all of it, 1->0 is back.")),
            },
        };
        let ease = self.ease(n, toks, Easing::default());
        self.spec.moves.push(MoveSpec {
            line: n,
            target: target.clone(),
            property: property_index("pos").expect("a registry row"),
            start,
            end,
            from: None,
            to: Value::Vec2([0.0; 2]),
            ease,
            along: Some(Along { path: path.clone(), from, to, heading: option(toks, "heading").is_some_and(is_on) }),
        });
    }

    fn repeat(&mut self, n: u32, toks: &[String]) {
        let (Some(id), Some(source)) = (toks.get(1).filter(|t| !is_option(t)), toks.get(2).filter(|t| !is_option(t))) else {
            return self.ir.error(n, "repeat needs a name and what to repeat: repeat ring dot count:8 layout:ring radius:80.");
        };
        let get = |key: &str| option(toks, key).and_then(number);
        let gap = get("gap").or(get("spacing")).unwrap_or(36.0).clamp(-2000.0, 2000.0);
        let count = get("count").unwrap_or(6.0).clamp(1.0, 400.0) as usize;
        let layout = match option(toks, "layout").unwrap_or("row") {
            "ring" | "radial" | "fan" => Layout::Ring { radius: get("radius").unwrap_or(80.0).clamp(0.0, 2000.0) },
            "row" => Layout::Row { gap },
            "grid" => {
                let columns = get("cols").or(get("columns")).unwrap_or((count as f64).sqrt().ceil());
                Layout::Grid { gap, columns: columns.clamp(1.0, 100.0) as usize }
            }
            "spiral" => Layout::Spiral { gap: get("gap").or(get("spacing")).unwrap_or(9.0).clamp(0.0, 400.0) },
            other => return self.ir.error(n, format!("No layout is called \"{other}\". fix: ring, row, grid or spiral.")),
        };
        self.spec.repeats.push(RepeatSpec {
            line: n,
            id: id.clone(),
            source: source.clone(),
            count,
            layout,
            stagger: get("stagger").unwrap_or(0.0).clamp(0.0, 5.0),
            face: option(toks, "face").is_some_and(|v| is_on(v) || v == "out"),
        });
    }
}

/// `key:value` with a plain key, so a label like `F: force` is still words.
fn is_option(tok: &str) -> bool {
    tok.split_once(':').is_some_and(|(key, value)| {
        !key.is_empty() && !value.is_empty() && !value.starts_with(' ') && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    })
}

fn clip(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}
