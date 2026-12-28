//! A solid built from simple shapes, with sharp edges or in clay, cut open and measured.
//! `render::sculpt` does the geometry; this reads the lines.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use crate::script::{option, words};
use render::glam::{DAffine3, DMat3, DQuat, DVec3, EulerRot};
use render::sculpt::{compile, Cut, Finish, Piece, SculptSpec, Solid, MAX_SHAPES};
use render::sdf::{Blend, Primitive};
use render::RenderError;

const MAX_LENGTH: f64 = 1000.0;
const MIN_LENGTH: f64 = 1e-3;
const DEFAULT_MELT: f64 = 0.25;
const KEYS: &[&str] = &[
    "size", "r", "h", "top", "pipe", "sides", "round", "k", "at", "rot", "axis", "color", "label", "normal",
];
const COLORS: &[(&str, &str)] = &[
    ("red", "#c65d4e"), ("orange", "#d9822b"), ("yellow", "#d8b13c"), ("gold", "#c9a227"), ("green", "#5fa777"),
    ("teal", "#3f9d9a"), ("blue", "#4c8fc4"), ("purple", "#8a78b8"), ("pink", "#cf7f9c"), ("brown", "#8c6246"),
    ("copper", "#b87449"), ("steel", "#8f9ba6"), ("grey", "#8b9096"), ("gray", "#8b9096"), ("white", "#e8e6df"),
    ("black", "#3a3f45"),
];

fn number(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite() && v.abs() <= MAX_LENGTH)
}

/// `x,y,z` with or without brackets, or one number for all three.
fn vector(raw: &str) -> Option<DVec3> {
    let parts: Vec<f64> = raw.trim_matches(['(', ')']).split(',').map(number).collect::<Option<_>>()?;
    match parts[..] {
        [v] => Some(DVec3::splat(v)),
        [x, y, z] => Some(DVec3::new(x, y, z)),
        _ => None,
    }
}

fn direction(raw: &str) -> Option<DVec3> {
    let (sign, name) = raw.strip_prefix('-').map_or((1.0, raw), |rest| (-1.0, rest));
    match name {
        "x" => Some(DVec3::X * sign),
        "y" => Some(DVec3::Y * sign),
        "z" => Some(DVec3::Z * sign),
        _ => vector(raw).filter(|v| raw.contains(',') && v.length() > 1e-6),
    }
}

fn color(raw: &str) -> Option<String> {
    let raw = raw.to_ascii_lowercase();
    if let Some((_, hex)) = COLORS.iter().find(|(name, _)| *name == raw) {
        return Some(hex.to_string());
    }
    let hex = raw.strip_prefix('#').filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    match hex.len() {
        3 => Some(hex.chars().fold("#".to_string(), |out, c| out + &format!("{c}{c}"))),
        6 => Some(format!("#{hex}")),
        _ => None,
    }
}

/// `normal:(0, 1, 0)` is one word: spaces inside brackets go, unless they are quoted.
fn close_brackets(line: &str) -> String {
    let (mut depth, mut quoted) = (0i32, false);
    line.chars()
        .filter(|c| {
            match c {
                '"' => quoted = !quoted,
                '(' if !quoted => depth += 1,
                ')' if !quoted => depth -= 1,
                _ => {}
            }
            quoted || depth <= 0 || !c.is_whitespace()
        })
        .collect()
}

/// The options of one line. The first value that cannot be read is kept as the line's error.
struct Options {
    toks: Vec<String>,
    wrong: Option<String>,
}

impl Options {
    fn read<T>(&mut self, key: &str, want: &str, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
        let raw = option(&self.toks, key)?;
        let value = parse(raw);
        if value.is_none() && self.wrong.is_none() {
            self.wrong = Some(format!("{key}:{raw} is not {want}."));
        }
        value
    }

    fn length(&mut self, key: &str, or: f64) -> f64 {
        self.read(key, "a length above 0", |r| number(r).filter(|v| *v >= MIN_LENGTH)).unwrap_or(or)
    }

    fn lengths(&mut self, key: &str, or: f64) -> DVec3 {
        self.read(key, "one length above 0, or three like 2,1,1", |r| vector(r).filter(|v| v.min_element() >= MIN_LENGTH))
            .unwrap_or(DVec3::splat(or))
    }

    fn text(&self, key: &str) -> Option<String> {
        option(&self.toks, key).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
    }

    /// Words that are not `key:value`.
    fn bare(&self) -> Vec<String> {
        self.toks[1..].iter().filter(|w| key_of(w).is_none()).cloned().collect()
    }
}

fn key_of(word: &str) -> Option<&str> {
    let (key, _) = word.split_once(':')?;
    (!key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase())).then_some(key)
}

/// One line as options, with the long names people reach for read as the short ones.
fn options(line: &str) -> Options {
    let mut o = Options { toks: words(&close_brackets(line)), wrong: None };
    for word in o.toks.iter_mut().skip(1) {
        let Some(key) = key_of(word) else { continue };
        let short = match key {
            "radius" => "r",
            "height" => "h",
            "position" | "center" | "offset" => "at",
            known if KEYS.contains(&known) => continue,
            other => {
                o.wrong = Some(format!("There is no option {other}. Use {}.", KEYS.join(", ")));
                continue;
            }
        };
        *word = format!("{short}{}", &word[key.len()..]);
    }
    o
}

/// The shape a word names, and whether it is asked for in clay.
fn shape(verb: &str, o: &mut Options) -> Option<(Primitive, bool)> {
    let (name, clay) = verb.strip_prefix("sdf_").map_or((verb, false), |name| (name, true));
    let shape = match name {
        "box" | "cube" | "rounded_box" => {
            let size = o.lengths("size", 1.0);
            let given = o.read("round", "a number from 0", |r| number(r).filter(|v| *v >= 0.0));
            let or = if name == "rounded_box" { size.min_element() * 0.15 } else { 0.0 };
            Primitive::RoundedBox { size, round: given.unwrap_or(or) }
        }
        "sphere" | "ball" => Primitive::Sphere { radius: o.length("r", 0.5) },
        "cylinder" => Primitive::Cylinder { radius: o.length("r", 0.5), height: o.length("h", 1.0) },
        "cone" => Primitive::Cone {
            bottom: o.length("r", 0.5),
            top: o.read("top", "a number from 0", |r| number(r).filter(|v| *v >= 0.0)).unwrap_or(0.0),
            height: o.length("h", 1.0),
        },
        "prism" => Primitive::Prism {
            sides: o.read("sides", "a whole number from 3 to 24", |r| r.parse().ok().filter(|n| (3..=24).contains(n))).unwrap_or(6),
            radius: o.length("r", 0.5),
            height: o.length("h", 1.0),
        },
        "capsule" => {
            let radius = o.length("r", 0.25);
            Primitive::Capsule { radius, height: o.length("h", 1.0).max(2.0 * radius) }
        }
        "torus" => {
            let major = o.length("r", 0.5);
            Primitive::Torus { major, minor: o.length("pipe", major * 0.3) }
        }
        "ellipsoid" => Primitive::Ellipsoid { radii: o.lengths("r", 0.5) },
        _ => return None,
    };
    Some((shape, clay))
}

fn combination(verb: &str) -> Option<(Blend, bool)> {
    let (name, smooth) = verb.strip_prefix("smooth_").map_or((verb, false), |name| (name, true));
    Some(match name {
        "union" | "add" => (Blend::Union, smooth),
        "blend" => (Blend::Union, true),
        "subtract" | "difference" => (Blend::Subtract, smooth),
        "intersect" | "intersection" => (Blend::Intersect, smooth),
        _ => return None,
    })
}

/// Turns the z axis onto the one named by moving the axes round, which is exact.
fn along(axis: DVec3) -> Option<DMat3> {
    let turn = match axis.abs().to_array() {
        [1.0, 0.0, 0.0] => DMat3::from_cols(DVec3::Y, DVec3::Z, DVec3::X),
        [0.0, 1.0, 0.0] => DMat3::from_cols(DVec3::Z, DVec3::X, DVec3::Y),
        [0.0, 0.0, 1.0] => DMat3::IDENTITY,
        _ => return None,
    };
    let over = DMat3::from_cols(DVec3::X, DVec3::NEG_Y, DVec3::NEG_Z);
    Some(if axis.min_element() < 0.0 { turn * over } else { turn })
}

/// A solid on the table. One that went into another is no longer shown, but can be used again.
struct Made {
    piece: Piece,
    used: bool,
}

#[derive(Default)]
struct Draft {
    made: Vec<Made>,
    cut: Option<(u32, Cut)>,
    finish: Option<Finish>,
    units: String,
    shapes: usize,
}

impl Draft {
    fn put(&mut self, piece: Piece) {
        self.made.retain(|m| m.piece.id != piece.id);
        self.made.push(Made { piece, used: false });
    }

    /// A name for a solid that was given none: `sphere`, then `sphere2`.
    fn unnamed(&self, base: &str) -> String {
        (1..)
            .map(|n| if n == 1 { base.to_string() } else { format!("{base}{n}") })
            .find(|id| self.made.iter().all(|m| m.piece.id != *id))
            .unwrap_or_default()
    }

    fn shape(&mut self, verb: &str, shape: (Primitive, bool), o: &mut Options) -> Result<(), String> {
        self.shapes += 1;
        if self.shapes > MAX_SHAPES {
            return Err(format!("A sculpt holds {MAX_SHAPES} shapes; this one was left out."));
        }
        let round_axis = !matches!(shape.0, Primitive::RoundedBox { .. } | Primitive::Sphere { .. } | Primitive::Ellipsoid { .. });
        let axis = o.read("axis", "x, y or z", |r| direction(r).and_then(along));
        let axis = if round_axis { axis.or_else(|| along(DVec3::Y)) } else { None };
        let turn = o.read("rot", "three angles like 0,45,0", vector).map(|r| r * std::f64::consts::PI / 180.0);
        let turn = turn.map_or(DMat3::IDENTITY, |r| DMat3::from_quat(DQuat::from_euler(EulerRot::ZYX, r.z, r.y, r.x)));
        let at = o.read("at", "a position like 0,1,0", |r| vector(r).filter(|_| r.contains(','))).unwrap_or(DVec3::ZERO);
        let solid = Solid::Shape {
            shape: shape.0,
            place: DAffine3 { matrix3: turn * axis.unwrap_or(DMat3::IDENTITY), translation: at },
            clay: shape.1,
        };
        let bare = o.bare();
        let id = bare.first().cloned().unwrap_or_else(|| self.unnamed(verb.trim_start_matches("sdf_")));
        let label = o.text("label").or_else(|| bare.get(1).cloned()).unwrap_or_else(|| id.clone());
        let color = o.read("color", "a colour like #4c8fc4 or blue", color);
        self.put(Piece { id, label, color, solid });
        Ok(())
    }

    fn combine(&mut self, verb: &str, how: Blend, smooth: bool, o: &mut Options) -> Result<(), String> {
        let k = o.read("k", "a number from 0", |r| number(r).filter(|v| *v >= 0.0));
        let melt = k.unwrap_or(if smooth { DEFAULT_MELT } else { 0.0 });
        let bare = o.bare();
        let known = |id: &str| self.made.iter().position(|m| m.piece.id == id);
        // `subtract part block bore` names the result; `subtract block bore` keeps the first name.
        let (name, named) = match bare.split_first() {
            Some((first, rest)) if known(first).is_none() => (Some(first.clone()), rest),
            _ => (None, &bare[..]),
        };
        let mut from: Vec<usize> = Vec::new();
        for id in named {
            from.push(known(id).ok_or_else(|| {
                let all: Vec<&str> = self.made.iter().map(|m| m.piece.id.as_str()).collect();
                format!("There is no solid \"{id}\" yet. So far: {}.", all.join(", "))
            })?);
        }
        if from.is_empty() {
            from = (0..self.made.len()).filter(|i| !self.made[*i].used).collect();
        }
        if from.len() < 2 {
            return Err(format!("{verb} needs two solids, like {verb} part block bore."));
        }
        let first = self.made[from[0]].piece.clone();
        let parts = from.iter().map(|i| self.made[*i].piece.solid.clone()).collect();
        for i in from {
            self.made[i].used = true;
        }
        let id = name.unwrap_or_else(|| first.id.clone());
        let label = o.text("label").unwrap_or_else(|| if first.id == id { first.label } else { id.clone() });
        let color = o.read("color", "a colour like #4c8fc4 or blue", color).or(first.color);
        self.put(Piece { id, label, color, solid: Solid::Combined { how, melt, parts } });
        Ok(())
    }

    fn slice(&mut self, line: u32, o: &mut Options) -> Result<(), String> {
        let bare = o.bare();
        let side = o.read("normal", "x, y, z or a direction like (0,1,0)", direction);
        let side = side.or_else(|| bare.first().and_then(|w| direction(w)));
        let offset = o.read("at", "one number", number);
        let normal = side.ok_or("A slice needs its direction, like slice normal:(0,1,0) at:0.5.")?;
        // `at` counts along the direction as written, so 2,0,0 and 1,0,0 are one plane.
        self.cut = Some((line, Cut { normal: normal.normalize(), offset: offset.unwrap_or(0.0), label: o.text("label") }));
        Ok(())
    }

    fn read(&mut self, line: u32, verb: &str, o: &mut Options) -> Option<Result<(), String>> {
        if let Some(found) = shape(verb, o) {
            return Some(self.shape(verb, found, o));
        }
        if let Some((how, smooth)) = combination(verb) {
            return Some(self.combine(verb, how, smooth, o));
        }
        Some(match verb {
            "slice" | "cut" => self.slice(line, o),
            "shader" | "look" => match o.bare().first().map(String::as_str) {
                Some("tactile-clay" | "clay") => {
                    self.finish = Some(Finish::TactileClay);
                    Ok(())
                }
                Some("technical-cutaway" | "technical") => {
                    self.finish = Some(Finish::TechnicalCutaway);
                    Ok(())
                }
                _ => Err("The shader is tactile-clay or technical-cutaway.".into()),
            },
            "units" => {
                self.units = o.bare().first().map(|u| u.chars().take(12).collect()).unwrap_or_default();
                Ok(())
            }
            _ => return None,
        })
    }
}

crate::form!(
    Sculpt,
    FormCard {
        id: "sculpt",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Build one solid by adding, cutting or melting shapes, slice it open, and read its true volume, surface and section.",
        keywords: &[
            "sculpt", "solid", "solids", "volume", "slice", "boolean", "csg", "clay", "sculpture", "blend", "intersection",
            "cross-section", "embryo", "blob",
        ],
        syntax_hint: "box|sphere|cylinder|cone|prism|capsule|torus|ellipsoid ID size:x,y,z r: h: at:x,y,z axis:x color: (sdf_ for clay) · union|subtract|intersect ID A B · smooth_union|smooth_subtract ID A B k:0.25 · slice normal:(x,y,z) at:d · shader tactile-clay|technical-cutaway · units cm",
        example: "box block size:2,1,2\ncylinder bore r:0.5 h:2\nsubtract part block bore label:\"Bored block\"\nslice normal:(1,0,0) at:0\nunits cm",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut draft = Draft::default();
        for (n, line) in block.lines() {
            let mut o = options(line);
            let verb = o.toks.first().map(|v| v.to_ascii_lowercase().replace('-', "_")).unwrap_or_default();
            match draft.read(n, &verb, &mut o) {
                None => ir.warn(n, format!("Skipped \"{line}\". Start with a shape, union, subtract, intersect, smooth_union, slice, shader or units.")),
                Some(Err(why)) => ir.error(n, why),
                Some(Ok(())) => {}
            }
            if let Some(wrong) = o.wrong {
                ir.error(n, wrong);
            }
        }
        let pieces: Vec<Piece> = draft.made.into_iter().filter(|m| !m.used).map(|m| m.piece).collect();
        if pieces.is_empty() {
            return;
        }
        let (cut_line, cut) = draft.cut.map_or((0, None), |(line, cut)| (line, Some(cut)));
        let made = match compile(&SculptSpec { pieces, cut, finish: draft.finish, units: draft.units }) {
            Ok(made) => made,
            Err(RenderError::InvalidInput(why)) => return ir.error(0, why),
            Err(other) => return ir.error(0, other.to_string()),
        };
        if let Some((low, high)) = made.cut_missed {
            ir.error(cut_line, format!("The slice misses: along it the solid runs from {low:.2} to {high:.2}. fix: at:{:.2}.", (low + high) / 2.0));
        }
        if let Ok(json) = serde_json::to_value(&made.scene) {
            ir.push(Op::Embed { id: ir.id("scene"), tag: KitTag::DidactumScene3d, json });
        }
    }
);
