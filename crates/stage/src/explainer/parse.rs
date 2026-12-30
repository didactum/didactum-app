//! Reads the lines into a [`Script`]. Parsing never fails: a slip is repaired or skipped and
//! said so in one line, and the rest of the scene still plays.
use std::collections::BTreeMap;

use render::glam::DVec3;
use render::motion::{Camera3D, Flow, Prim3D, Zone};

use super::words::{flow_word, number, option, point, slug, solid, solid_word, statements, zone_word, Tok};


pub const MAX_NODES: usize = 24;
pub const MAX_LINKS: usize = 24;
pub const MAX_BEATS: usize = 40;
const MAX_LABEL_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Box,
    Badge,
    Circle,
    Text,
    Equation,
    Arrow,
    Solid(Prim3D),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub line: u32,
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    pub zone: Zone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub line: u32,
    pub from: usize,
    pub to: usize,
    pub label: String,
}

/// One thing that happens. Indices are into [`Script::nodes`] and [`Script::links`].
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Show(usize),
    Connect(usize),
    Highlight(usize),
    Relabel(usize, String),
    Become(usize, usize),
    Hide(usize),
    Narrate(String),
    Pause(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub line: u32,
    pub message: String,
}

/// A parsed explainer. Each entry of `beats` happens at once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script {
    pub title: Option<String>,
    pub flow: Flow,
    pub camera: Camera3D,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub beats: Vec<Vec<(u32, Act)>>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Default)]
struct Parser {
    script: Script,
    /// The open `together` block: its beat, and the line it opened on.
    group: Option<(Vec<(u32, Act)>, u32)>,
    /// `together` was read and its `{` is due.
    waiting: bool,
}

impl Parser {
    fn note(&mut self, line: u32, message: impl Into<String>) {
        self.script.diagnostics.push(Diagnostic { line, message: message.into() });
    }

    fn act(&mut self, line: u32, act: Act) {
        match &mut self.group {
            Some((beat, _)) => {
                if let Act::Narrate(more) = &act {
                    let said = beat.iter_mut().find_map(|(_, a)| match a {
                        Act::Narrate(text) => Some(text),
                        _ => None,
                    });
                    if let Some(text) = said {
                        text.push(' ');
                        text.push_str(more);
                        return;
                    }
                }
                beat.push((line, act));
            }
            None if self.script.beats.len() < MAX_BEATS => self.script.beats.push(vec![(line, act)]),
            None => self.note(line, format!("Over {MAX_BEATS} beats; split this into two scenes.")),
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        let wanted = slug(name);
        let nodes = &self.script.nodes;
        // "sun" finds what is labelled "The Sun".
        let bare = |label: &str| slug(label).trim_start_matches("the-").to_string();
        nodes
            .iter()
            .position(|n| n.id.eq_ignore_ascii_case(name))
            .or_else(|| nodes.iter().position(|n| slug(&n.label) == wanted))
            .or_else(|| nodes.iter().position(|n| !wanted.is_empty() && bare(&n.label) == wanted))
    }

    fn add(&mut self, node: Node) -> Option<usize> {
        if self.script.nodes.len() >= MAX_NODES {
            self.note(node.line, format!("Over {MAX_NODES} things; \"{}\" was left out.", node.id));
            return None;
        }
        self.script.nodes.push(node);
        Some(self.script.nodes.len() - 1)
    }

    /// The node called `name`, drawing a box for it if a line forgot to.
    fn need(&mut self, line: u32, name: &str) -> Option<usize> {
        if let Some(found) = self.find(name) {
            return Some(found);
        }
        self.note(line, format!("Nothing was shown as \"{name}\", so a box was drawn for it."));
        let id = if slug(name).is_empty() { format!("n{}", self.script.nodes.len()) } else { slug(name) };
        let index = self.add(Node { line, id, kind: NodeKind::Box, label: name.to_string(), zone: Zone::Center })?;
        self.act(line, Act::Show(index));
        Some(index)
    }

    fn show(&mut self, line: u32, words: &[Tok]) {
        let Some(first) = words.first() else {
            return self.note(line, "show needs a kind and words: show box sun \"Sun\".");
        };
        let asked = first.text.to_ascii_lowercase();
        if asked == "arrow" && words.iter().any(|w| !w.quoted && w.text.contains("->")) {
            return self.connect(line, &words[1..]);
        }
        let solid_kind = solid_word(&asked);
        let flat_kind = match asked.as_str() {
            "box" | "rect" | "node" | "card" => Some(NodeKind::Box),
            "badge" | "pill" | "tag" => Some(NodeKind::Badge),
            "circle" | "dot" | "ball" => Some(NodeKind::Circle),
            "text" | "label" | "note" => Some(NodeKind::Text),
            "equation" | "eq" | "math" | "formula" => Some(NodeKind::Equation),
            "arrow" => Some(NodeKind::Arrow),
            _ => None,
        };
        let known = flat_kind.is_some() || solid_kind.is_some();
        // `show sun "Sun"`: no kind was written, so the first word is the name.
        let rest = if known && !first.quoted { &words[1..] } else { words };

        let (mut zone, mut opts, mut points) = (None, BTreeMap::new(), Vec::new());
        let (mut bare, mut label, mut numbers) = (Vec::new(), None, Vec::new());
        let mut i = 0;
        while i < rest.len() {
            let tok = &rest[i];
            let lower = tok.text.to_ascii_lowercase();
            if tok.quoted {
                label.get_or_insert_with(|| tok.text.clone());
            } else if let Some((key, value)) = option(tok) {
                if key == "zone" || key == "at" {
                    zone = zone_word(value).or(zone);
                } else {
                    opts.insert(key, value);
                }
            } else if matches!(lower.as_str(), "at" | "in" | "on") && rest.get(i + 1).is_some_and(|n| zone_word(&n.text).is_some()) {
                zone = zone_word(&rest[i + 1].text);
                i += 1;
            } else if let Some(p) = (solid_kind.is_some() && tok.text.contains(',')).then(|| point(&tok.text)).flatten() {
                points.push(p);
            } else if let Some(n) = solid_kind.and(number(&tok.text)) {
                numbers.push(n);
            } else if zone_word(&tok.text).is_some() && (label.is_some() || i + 1 == rest.len()) && !bare.is_empty() {
                zone = zone_word(&tok.text);
            } else {
                bare.push(tok.text.clone());
            }
            i += 1;
        }
        points.extend(numbers.as_chunks::<3>().0.iter().map(|c| DVec3::new(c[0], c[1], c[2])));

        let shape_word = bare.iter().map(|w| w.to_ascii_lowercase()).find(|w| {
            ["helix", "circle", "sine", "wave", "parabola", "saddle", "paraboloid", "bowl", "ripple", "dome"].contains(&w.as_str())
        });
        let id = bare.first().cloned();
        let trailing = bare.get(1..).map(|w| w.join(" ")).filter(|s| !s.is_empty());
        let id = id.or_else(|| label.as_deref().map(slug).filter(|s| !s.is_empty()));
        let id = id.unwrap_or_else(|| format!("{}{}", solid_kind.unwrap_or("n"), self.script.nodes.len() + 1));
        let kind = match solid_kind {
            Some(word) => NodeKind::Solid(solid(word, shape_word.as_deref(), &points, &opts)),
            None => flat_kind.unwrap_or_else(|| {
                self.note(line, format!("\"{asked}\" is not a kind, so it is drawn as a box."));
                NodeKind::Box
            }),
        };
        // A 3D thing has no words unless some were given; a flat one falls back to its name.
        let label = label.or(trailing.filter(|_| solid_kind.is_none())).unwrap_or_else(|| match kind {
            NodeKind::Solid(_) | NodeKind::Arrow => String::new(),
            _ => id.clone(),
        });
        let label: String = label.chars().take(MAX_LABEL_CHARS).collect();
        if self.script.nodes.iter().any(|n| n.id == id) {
            return self.note(line, format!("\"{id}\" is already shown. Use morph {id} \"new words\" to change it."));
        }
        let zone = zone.unwrap_or(Zone::Center);
        if let Some(index) = self.add(Node { line, id, kind, label, zone }) {
            self.act(line, Act::Show(index));
        }
    }

    fn connect(&mut self, line: u32, words: &[Tok]) {
        let mut ends: Vec<String> = Vec::new();
        let mut label = String::new();
        let mut join = true;
        for tok in words {
            if tok.quoted && !join && !ends.is_empty() {
                label = tok.text.chars().take(MAX_LABEL_CHARS).collect();
            } else if tok.quoted {
                ends.push(tok.text.clone());
                join = false;
            } else if let Some((_, value)) = option(tok).filter(|(k, _)| *k == "label") {
                label = value.to_string();
            } else {
                for (n, part) in tok.text.split("->").enumerate() {
                    join |= n > 0;
                    let part = part.trim_matches(|c| c == ':' || c == ',');
                    if part.eq_ignore_ascii_case("to") {
                        join = true;
                    } else if !part.is_empty() && (join || ends.len() < 2) {
                        ends.push(part.to_string());
                        join = false;
                    }
                }
            }
        }
        if ends.len() < 2 {
            return self.note(line, "connect needs two names: connect a -> b \"why\".");
        }
        let ids: Vec<Option<usize>> = ends.iter().map(|e| self.need(line, e)).collect();
        let last = ids.len() - 2;
        for (n, pair) in ids.windows(2).enumerate() {
            let (Some(from), Some(to)) = (pair[0], pair[1]) else { continue };
            if from == to {
                self.note(line, format!("\"{}\" was not connected to itself.", ends[n]));
            } else if self.script.links.len() >= MAX_LINKS {
                self.note(line, format!("Over {MAX_LINKS} connections; the rest are left out."));
            } else {
                let label = if n == last { label.clone() } else { String::new() };
                self.script.links.push(Link { line, from, to, label });
                self.act(line, Act::Connect(self.script.links.len() - 1));
            }
        }
    }

    fn statement(&mut self, line: u32, toks: &[Tok]) {
        let Some(first) = toks.first() else { return };
        let verb = first.text.to_ascii_lowercase();
        let verb = verb.trim_end_matches(':');
        let rest = &toks[1..];
        let said = || rest.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");
        match verb {
            "{" if self.waiting => {
                self.waiting = false;
                self.group = Some((Vec::new(), line));
            }
            "{" => {}
            "}" => self.close_group(),
            "together" | "parallel" => {
                if self.group.is_some() {
                    self.note(line, "together cannot hold another together; the inner one was joined to it.");
                } else {
                    self.waiting = true;
                }
            }
            "scene" | "title" => self.script.title = Some(said().chars().take(MAX_LABEL_CHARS).collect()).filter(|s: &String| !s.is_empty()),
            "layout" => match rest.first().and_then(|t| flow_word(&t.text)) {
                Some(flow) => self.script.flow = flow,
                None => self.note(line, "layout is row, column or grid."),
            },
            "camera" | "view" => self.camera(line, rest),
            "show" | "add" | "draw" | "display" | "create" => self.show(line, rest),
            "connect" | "arrow" => self.connect(line, rest),
            "highlight" | "emphasize" | "emphasise" | "pulse" | "focus" => {
                for tok in rest.iter().filter(|t| t.text != "and") {
                    match self.find(&tok.text) {
                        Some(i) => self.act(line, Act::Highlight(i)),
                        None => self.note(line, format!("Nothing is called \"{}\" to highlight.", tok.text)),
                    }
                }
            }
            "hide" | "remove" | "fade" => {
                for tok in rest.iter().filter(|t| !matches!(t.text.as_str(), "and" | "out")) {
                    match self.find(&tok.text) {
                        Some(i) => self.act(line, Act::Hide(i)),
                        None => self.note(line, format!("Nothing is called \"{}\" to hide.", tok.text)),
                    }
                }
            }
            "morph" | "transform" | "change" => self.morph(line, rest),
            "narrate" | "say" | "caption" => match said() {
                text if text.is_empty() => self.note(line, "narrate needs words in quotes."),
                text => self.act(line, Act::Narrate(text.chars().take(MAX_LABEL_CHARS * 2).collect())),
            },
            "pause" | "wait" | "hold" => {
                let secs = rest.first().and_then(|t| number(&t.text)).unwrap_or(1.0).clamp(0.2, 8.0);
                self.act(line, Act::Pause(secs));
            }
            _ if !first.quoted && (verb.contains("->") || rest.first().is_some_and(|t| !t.quoted && t.text.starts_with("->"))) => {
                self.connect(line, toks);
            }
            _ => {
                let raw = toks.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");
                self.note(line, format!("Skipped \"{raw}\"."));
            }
        }
    }

    fn morph(&mut self, line: u32, rest: &[Tok]) {
        let words: Vec<&Tok> = rest.iter().filter(|t| !matches!(t.text.as_str(), "->" | "to" | "into") || t.quoted).collect();
        let (Some(a), Some(b)) = (words.first(), words.get(1)) else {
            return self.note(line, "morph needs a name and what it becomes: morph a \"new words\".");
        };
        let Some(from) = self.find(&a.text) else {
            return self.note(line, format!("Nothing is called \"{}\" to morph.", a.text));
        };
        match self.find(&b.text).filter(|_| !b.quoted) {
            Some(to) if to != from => self.act(line, Act::Become(from, to)),
            _ => self.act(line, Act::Relabel(from, b.text.chars().take(MAX_LABEL_CHARS).collect())),
        }
    }

    fn camera(&mut self, line: u32, rest: &[Tok]) {
        let mut camera = self.script.camera;
        let mut key = String::new();
        for tok in rest {
            let (name, value) = option(tok).map_or((None, tok.text.as_str()), |(k, v)| (Some(k), v));
            if let Some(name) = name {
                key = name.to_ascii_lowercase();
            }
            match (number(value), value.to_ascii_lowercase().as_str()) {
                (_, "perspective") => camera.perspective = true,
                (_, "orthographic" | "ortho") => camera.perspective = false,
                (Some(v), _) => match key.as_str() {
                    "yaw" => camera.yaw = v,
                    "pitch" => camera.pitch = v,
                    "zoom" => camera.zoom = v,
                    _ => self.note(line, "camera takes yaw, pitch, zoom and perspective."),
                },
                (None, word) => key = word.to_string(),
            }
        }
        self.script.camera = camera.sanitized();
    }

    fn close_group(&mut self) {
        let Some((beat, _)) = self.group.take() else { return };
        if !beat.is_empty() && self.script.beats.len() < MAX_BEATS {
            self.script.beats.push(beat);
        }
    }
}

/// Reads a whole explainer. `lines` are `(line number, text)`.
pub fn parse<'a>(lines: impl Iterator<Item = (u32, &'a str)>) -> Script {
    let mut parser = Parser::default();
    for (n, raw) in lines {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("```") || line.starts_with('@') {
            continue;
        }
        // List bullets a model may put before each step.
        line = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line);
        let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 {
            line = line[digits..].strip_prefix(". ").or_else(|| line[digits..].strip_prefix(") ")).unwrap_or(line);
        }
        for statement in statements(line) {
            parser.statement(n, &statement);
        }
    }
    if let Some((_, opened)) = &parser.group {
        let opened = *opened;
        parser.note(opened, "together was not closed with }; it ends at the last line.");
        parser.close_group();
    }
    parser.script
}
