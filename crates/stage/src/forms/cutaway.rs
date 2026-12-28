//! A 3D assembly that opens up: described part by part, compiled by `render::cutaway`.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use crate::script::{option, words};
use render::cutaway::{compile, CutawaySpec, PartSpec, Ring, Shape, CUT_OPEN, MAX_PARTS};
use render::geom3d::kinematics::{Motion, MotionSpec};
use render::glam::{EulerRot, Quat, Vec2, Vec3};
use render::shader3d::Look;

const MAX_LEN: f32 = 100.0;
const MAX_CORNERS: usize = 64;
const KEYS: &[&str] = &[
    "size", "r", "h", "top", "inner", "pipe", "teeth", "bore", "pts", "depth", "wall", "at", "rot", "axis", "on",
    "in", "ring", "round", "color", "note", "explode", "floating",
];
const COLORS: &[(&str, &str)] = &[
    ("red", "#c65d4e"), ("orange", "#d9822b"), ("yellow", "#d8b13c"), ("gold", "#c9a227"), ("green", "#5fa777"),
    ("teal", "#3f9d9a"), ("blue", "#4c8fc4"), ("purple", "#8a78b8"), ("pink", "#cf7f9c"), ("brown", "#8c6246"),
    ("copper", "#b87449"), ("steel", "#8f9ba6"), ("grey", "#8b9096"), ("gray", "#8b9096"), ("white", "#e8e6df"),
    ("black", "#3a3f45"),
];

fn number(raw: &str) -> Option<f32> {
    raw.trim().parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(-MAX_LEN, MAX_LEN))
}

fn numbers(raw: &str) -> Option<Vec<f32>> {
    raw.trim_matches(['(', ')']).split(',').map(number).collect()
}

/// `x,y,z`, or one number for all three.
fn vector(raw: &str) -> Option<Vec3> {
    match numbers(raw)?[..] {
        [v] => Some(Vec3::splat(v)),
        [x, y, z] => Some(Vec3::new(x, y, z)),
        _ => None,
    }
}

fn axis(raw: &str) -> Option<Vec3> {
    let (sign, name) = raw.strip_prefix('-').map_or((1.0, raw), |rest| (-1.0, rest));
    Some(sign * match name {
        "x" => Vec3::X,
        "y" => Vec3::Y,
        "z" => Vec3::Z,
        _ => return None,
    })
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

/// The options of one line; the first value that cannot be read is kept as the line's error.
struct Options<'a> {
    toks: &'a [String],
    bad: Option<String>,
}

impl<'a> Options<'a> {
    fn new(toks: &'a [String]) -> Self {
        Self { toks, bad: None }
    }

    fn raw(&self, key: &str) -> Option<&'a str> {
        option(self.toks, key)
    }

    fn read<T>(&mut self, key: &str, want: &str, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
        let raw = self.raw(key)?;
        let value = parse(raw);
        if value.is_none() && self.bad.is_none() {
            self.bad = Some(format!("{key}:{raw} is not {want}."));
        }
        value
    }

    /// A length above 0, or `or` when it is not given.
    fn length(&mut self, key: &str, or: f32) -> f32 {
        self.read(key, "a number above 0", |r| number(r).filter(|v| *v > 1e-3)).unwrap_or(or)
    }

    fn outline(&mut self) -> Vec<Vec2> {
        self.read("pts", "three or more corners like \"0,0;1,0;1,2\"", |raw| {
            let corners: Vec<Vec2> = raw
                .split(';')
                .filter(|p| !p.trim().is_empty())
                .map(|p| match numbers(p)?[..] {
                    [x, y] => Some(Vec2::new(x, y)),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            (3..=MAX_CORNERS).contains(&corners.len()).then_some(corners)
        })
        .unwrap_or_default()
    }

    fn shape(&mut self, name: &str) -> Option<Shape> {
        if matches!(name, "lathe" | "extrude") && self.raw("pts").is_none() {
            self.bad = Some(format!("{name} needs its outline, pts:\"0,0;1,0;1,2\"."));
        }
        Some(match name {
            "box" => Shape::Box {
                size: self
                    .read("size", "one size above 0, or three like 2,1,0.5", |r| vector(r).filter(|v| v.min_element() > 1e-3))
                    .unwrap_or(Vec3::ONE),
            },
            "sphere" => Shape::Sphere {
                radii: self
                    .read("r", "one radius above 0, or three like 1,0.8,1", |r| vector(r).filter(|v| v.min_element() > 1e-3))
                    .unwrap_or(Vec3::splat(0.5)),
            },
            "cylinder" => Shape::Cylinder { r: self.length("r", 0.5), h: self.length("h", 1.0) },
            "cone" => Shape::Cone {
                r: self.length("r", 0.5),
                top: self.read("top", "a number", |r| number(r).filter(|v| *v >= 0.0)).unwrap_or(0.0),
                h: self.length("h", 1.0),
            },
            "tube" => {
                let r = self.length("r", 0.5);
                let inner = self.length("inner", r * 0.8);
                if inner >= r && self.bad.is_none() {
                    self.bad = Some(format!("inner:{inner} must be smaller than r:{r}."));
                }
                Shape::Tube { r, inner, h: self.length("h", 1.0) }
            }
            "torus" => {
                let r = self.length("r", 0.5);
                Shape::Torus { r, pipe: self.length("pipe", r * 0.25).min(r * 0.98) }
            }
            "lathe" => Shape::Lathe { outline: self.outline() },
            "extrude" => Shape::Extrude { outline: self.outline(), depth: self.length("depth", 0.3) },
            "gear" => Shape::Gear {
                teeth: self.read("teeth", "a whole number from 6 to 60", |r| r.parse().ok().filter(|t| (6..=60).contains(t))).unwrap_or(16),
                r: self.length("r", 0.5),
                bore: self.read("bore", "a number", |r| number(r).filter(|v| *v >= 0.0)).unwrap_or(0.0),
                h: self.length("h", 0.25),
            },
            _ => return None,
        })
    }
}

/// What has been read of the block.
#[derive(Default)]
struct Draft {
    spec: CutawaySpec,
    lines: Vec<u32>,
    has_cut: bool,
}

impl Draft {
    fn find(&self, id: &str) -> Result<usize, String> {
        self.spec
            .parts
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| format!("No part \"{id}\" above this line. fix: declare it first with part {id} SHAPE."))
    }

    fn list(&self, ids: Option<&String>) -> Result<Vec<usize>, String> {
        let ids = ids.ok_or("Name the part to move, e.g. turn rotor.")?;
        ids.split(',').filter(|id| !id.is_empty()).map(|id| self.find(id)).collect()
    }

    fn part(&mut self, n: u32, toks: &[String], ir: &mut Ir) -> Result<(), String> {
        let (Some(id), Some(shape_name)) = (toks.get(1), toks.get(2)) else {
            return Err(format!("{} needs an id and a shape, e.g. {0} rotor cylinder r:0.5 h:1.", toks[0]));
        };
        if self.spec.parts.iter().any(|p| p.id == *id) {
            return Err(format!("\"{id}\" is already a part. fix: give this one another id."));
        }
        if self.spec.parts.len() >= MAX_PARTS {
            return Err(format!("At most {MAX_PARTS} parts; \"{id}\" was left out. fix: use ring:N for repeated parts."));
        }
        let mut o = Options::new(toks);
        let shape = o.shape(&shape_name.to_ascii_lowercase()).ok_or_else(|| {
            format!("No shape \"{shape_name}\". Use box, sphere, cylinder, cone, tube, torus, lathe, extrude or gear.")
        })?;
        let mut part = PartSpec::new(id, shape);
        part.shell = toks[0] == "shell";
        part.wall = o.read("wall", "a number above 0", |r| number(r).filter(|v| *v > 1e-3));
        part.floating = matches!(o.raw("floating"), Some("true" | "yes" | "on")) || toks[3..].iter().any(|t| t == "floating");
        part.note = o.raw("note").map(|t| t.chars().take(140).collect());
        part.explode = o.read("explode", "a direction like 0,2,0", vector);
        part.color = o.read("color", "a colour like steel or #8f9ba6", color);
        let stand = o.read("axis", "x, y or z", axis).unwrap_or(Vec3::Y);
        let tilt = o.read("rot", "three angles like 0,45,0", vector).unwrap_or(Vec3::ZERO) * (std::f32::consts::PI / 180.0);
        part.turn = Quat::from_euler(EulerRot::XYZ, tilt.x, tilt.y, tilt.z) * Quat::from_rotation_arc(Vec3::Y, stand);
        let round = o.read("round", "x, y or z", axis).unwrap_or(Vec3::Y);
        part.ring = o
            .read("ring", "a whole number from 2 to 48", |r| r.parse().ok().filter(|c| (2..=48).contains(c)))
            .map(|count| Ring { count, axis: round });
        part.at = o.read("at", "a place like 0,1,0", vector).unwrap_or(Vec3::ZERO);
        for t in &toks[3..] {
            match t.split_once(':') {
                Some((key, _)) if KEYS.contains(&key) => {}
                Some((key, value)) if !key.contains(' ') && !value.starts_with(' ') => {
                    ir.warn(n, format!("\"{id}\" does not use {key}:."));
                }
                _ if t == "floating" => {}
                _ => part.label = t.chars().take(48).collect(),
            }
        }
        if let Some(bad) = o.bad {
            return Err(bad);
        }
        for (key, on_top) in [("on", true), ("in", false)] {
            let Some(under) = o.toks.iter().find_map(|t| t.strip_prefix(key)?.strip_prefix(':')) else { continue };
            let base = self.spec.parts[self.find(under)?].mesh(12).map_err(plain)?.bounds();
            let here = PartSpec { at: Vec3::ZERO, ring: None, ..part.clone() }.mesh(12).map_err(plain)?.bounds();
            let rise = if on_top { Vec3::Y * (base.size().y + here.size().y) * 0.5 } else { Vec3::ZERO };
            part.at += base.center() + rise - here.center();
        }
        part.mesh(12).map_err(plain)?;
        self.spec.parts.push(part);
        self.lines.push(n);
        Ok(())
    }

    /// The point a part turns about unless told otherwise.
    fn hub(&self, i: usize) -> Vec3 {
        let p = &self.spec.parts[i];
        if p.ring.is_some() { Vec3::ZERO } else { p.at }
    }

    fn movement(&mut self, toks: &[String]) -> Result<(), String> {
        let ids = self.list(toks.get(1))?;
        let Some(&first) = ids.first() else { return Err("Name the part to move, e.g. turn rotor.".into()) };
        let mut o = Options::new(toks);
        let lag = o.read("lag", "a number from 0 to 0.5", |r| number(r).filter(|v| (0.0..=0.5).contains(v))).unwrap_or(0.0);
        let turns = o.read("turns", "a number up to 20", |r| number(r).filter(|v| *v != 0.0 && v.abs() <= 20.0)).unwrap_or(1.0);
        let along = o.read("axis", "x, y or z", axis);
        let mut moves: Vec<(usize, Motion)> = Vec::new();
        match toks[0].as_str() {
            "turn" => {
                let about = o.raw("about").map(|id| self.find(id)).transpose()?.unwrap_or(first);
                // A solid of revolution turns about its own axis.
                let axis = along.unwrap_or_else(|| self.spec.parts[about].turn * Vec3::Y);
                let motion = Motion::Turn { pivot: self.hub(about), axis, turns };
                moves.extend(ids.iter().map(|i| (*i, motion.clone())));
            }
            "slide" => {
                let by = o.read("by", "a move like 0,1,0", vector);
                if by.is_none() && o.bad.is_none() {
                    return Err("slide needs how far, e.g. slide valve by:0,0.4,0.".into());
                }
                moves.extend(ids.iter().map(|i| (*i, Motion::Slide { by: by.unwrap_or_default() })));
            }
            "mesh" => {
                let driver = self.find(o.raw("with").ok_or("mesh needs the gear that drives it, e.g. mesh small with:big.")?)?;
                moves.push((first, self.engage(first, driver)?));
            }
            _ => {
                let (Some(rod), Some(head)) = (o.raw("rod"), o.raw("piston")) else {
                    return Err("crank needs its rod and piston, e.g. crank wheel rod:arm piston:head throw:0.4.".into());
                };
                let (rod, head) = (self.find(rod)?, self.find(head)?);
                let axis = along.unwrap_or(Vec3::Z);
                let pivot = self.hub(first);
                let toward = (self.spec.parts[head].at - pivot).reject_from(axis);
                let throw = o.length("throw", toward.length() * 0.25);
                let length = toward.length() - throw;
                if length <= throw && o.bad.is_none() {
                    return Err(format!("The rod is too short for throw:{throw}. fix: put the piston at least {:.2} from the crank, or lower throw.", throw * 2.1));
                }
                let toward = toward.normalize_or(Vec3::Y);
                moves.extend(ids.iter().map(|i| (*i, Motion::Turn { pivot, axis, turns })));
                moves.push((rod, Motion::Rod { pin: pivot + toward * throw, axis, toward, throw, rod: length, turns }));
                moves.push((head, Motion::Piston { axis, toward, throw, rod: length, turns }));
            }
        }
        if let Some(bad) = o.bad {
            return Err(bad);
        }
        for (i, motion) in moves {
            self.spec.parts[i].motion = Some(MotionSpec { motion, lag });
        }
        Ok(())
    }

    /// Puts `gear` where its teeth fall between the driver's, and turns it by the tooth ratio.
    fn engage(&mut self, gear: usize, driver: usize) -> Result<Motion, String> {
        let (a, b) = (&self.spec.parts[driver], &self.spec.parts[gear]);
        let (Shape::Gear { teeth: ta, r: ra, .. }, Shape::Gear { teeth: tb, r: rb, .. }) = (&a.shape, &b.shape) else {
            return Err("mesh joins two parts of shape gear.".into());
        };
        let Some(MotionSpec { motion: Motion::Turn { axis, turns, .. }, .. }) = &a.motion else {
            return Err(format!("\"{}\" does not turn yet. fix: add turn {0} above this line.", a.id));
        };
        let (axis, turns) = (*axis, -turns * *ta as f32 / *tb as f32);
        // In the driver's own frame, where a tooth points along +X and angles run about +Y.
        let apart = a.turn.inverse() * (b.at - a.at);
        let toward = Vec3::new(apart.x, 0.0, apart.z).normalize_or(Vec3::X);
        let angle = (-toward.z).atan2(toward.x);
        let tau = std::f32::consts::TAU;
        let phase = (*ta as f32 * angle / tau).rem_euclid(1.0);
        let turned = angle + std::f32::consts::PI - (0.5 - phase) * tau / *tb as f32;
        let place = a.at + a.turn * (toward * (ra + rb) + Vec3::Y * apart.y);
        let facing = a.turn * Quat::from_rotation_y(turned);
        let part = &mut self.spec.parts[gear];
        (part.at, part.turn) = (place, facing);
        Ok(Motion::Turn { pivot: place, axis, turns })
    }

    fn setting(&mut self, toks: &[String]) -> Result<(), String> {
        let mut o = Options::new(toks);
        let value = toks.get(1).map(String::as_str).unwrap_or_default();
        match toks[0].as_str() {
            "cut" => {
                self.spec.cut = axis(value).ok_or("cut needs the side it opens: x, y, z, -x, -y or -z.")?;
                self.spec.cut_at = o.read("at", "a number", number).unwrap_or(0.0);
                // `at` is measured along the axis, whichever way the cut faces.
                self.spec.cut_at *= self.spec.cut.element_sum();
                if let Some(open) = o.read("open", "a number from 0 to 1", |r| number(r).filter(|v| (0.0..=1.0).contains(v))) {
                    self.spec.open = open;
                } else {
                    self.has_cut = true;
                }
            }
            "look" => self.spec.look = Look::parse(value).ok_or("look is technical, cel, ink or clay.")?,
            "view" => {
                self.spec.view =
                    Some(vector(value).filter(|v| *v != Vec3::ZERO).ok_or("view needs where to stand, e.g. view 1,0.5,2.")?);
            }
            _ => {
                self.spec.cycle = number(value).filter(|v| (0.5..=30.0).contains(v)).ok_or("cycle is 0.5 to 30 seconds.")?;
            }
        }
        o.bad.map_or(Ok(()), Err)
    }
}

/// An error in the learner's terms, without the crate's own prefix.
fn plain(e: render::RenderError) -> String {
    match e {
        render::RenderError::InvalidInput(why) => why,
        other => other.to_string(),
    }
}

crate::form!(
    Cutaway,
    FormCard {
        id: "cutaway",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Open up a real 3D object to turn, slice and pull apart: engines, machines, organs, cells, planets, buildings.",
        keywords: &[
            "cutaway", "3d", "assembly", "exploded", "engine", "motor", "gearbox", "gears", "piston", "pump", "turbine",
            "mechanism", "machine", "anatomy", "organ", "inside",
        ],
        syntax_hint: "part|shell ID box|sphere|cylinder|cone|tube|torus|lathe|extrude|gear r: h: size:x,y,z wall: at:x,y,z on:ID in:ID axis:x ring:N color: \"Label\" note:\"…\" · turn IDS · slide ID by:x,y,z · mesh GEAR with:GEAR · crank ID rod:ID piston:ID throw: · cut x|y|z at: · look technical|cel|ink|clay",
        example: "shell case cylinder r:1 h:2 wall:0.1 \"Casing\"\npart magnets tube r:0.9 inner:0.7 h:1.4 color:red \"Magnets\" note:\"Stay still\"\npart rotor cylinder r:0.6 h:1.2 color:copper \"Rotor\" note:\"Its current pushes against the magnets\"\npart shaft cylinder r:0.12 h:3 color:steel \"Shaft\"\nturn rotor,shaft",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut draft = Draft { spec: CutawaySpec { open: -1.0, ..Default::default() }, ..Default::default() };
        for (n, line) in block.lines() {
            let toks = words(line);
            let done = match toks.first().map(String::as_str) {
                Some("part" | "shell") => draft.part(n, &toks, ir),
                Some("turn" | "slide" | "mesh" | "crank") => draft.movement(&toks),
                Some("cut" | "look" | "view" | "cycle") => draft.setting(&toks),
                _ => {
                    ir.warn(n, format!("Skipped \"{line}\". Start with part, shell, turn, slide, mesh, crank, cut, look, view or cycle."));
                    continue;
                }
            };
            if let Err(why) = done {
                ir.error(n, why);
            }
        }
        if draft.spec.parts.is_empty() {
            return;
        }
        if draft.spec.open < 0.0 {
            let shells = draft.spec.parts.iter().any(|p| p.shell);
            draft.spec.open = if shells { CUT_OPEN } else { f32::from(draft.has_cut) };
        }
        let made = match compile(&draft.spec) {
            Ok(made) => made,
            Err(e) => return ir.error(0, plain(e)),
        };
        for loose in made.loose {
            let line = draft.spec.parts.iter().position(|p| p.id == loose.part).map_or(0, |i| draft.lines[i]);
            ir.error(line, format!("\"{}\" touches nothing: it is {:.2} from \"{}\". {}", loose.part, loose.gap, loose.nearest, loose.fix));
        }
        // By way of text: a direct conversion widens each f32 and prints seventeen digits.
        let json = serde_json::to_string(&made.scene).and_then(|text| serde_json::from_str(&text));
        if let Ok(json) = json {
            ir.push(Op::Embed { id: ir.id("scene"), tag: KitTag::DidactumScene3d, json });
        }
    }
);

#[cfg(test)]
mod tests {
    use crate::ir::{KitTag, Op, Severity};
    use crate::Session;
    use render::glam::{Quat, Vec3};
    use serde_json::Value;

    fn session(body: &str) -> Session {
        let mut s = Session::new("t");
        for line in format!("@cutaway\n{body}\n@end\n").lines() {
            s.feed(&format!("{line}\n"));
        }
        s.finish();
        s
    }

    fn scene(s: &Session) -> Value {
        s.scene()
            .iter()
            .find_map(|(_, op)| match op {
                Op::Embed { tag: KitTag::DidactumScene3d, json, .. } => Some(json.clone()),
                _ => None,
            })
            .expect("a scene")
    }

    fn errors(s: &Session) -> Vec<String> {
        s.findings().iter().filter(|f| f.severity == Severity::Error).map(|f| f.message.clone()).collect()
    }

    fn vec3(v: &Value) -> Vec3 {
        Vec3::from_slice(&v.as_array().unwrap().iter().take(3).map(|n| n.as_f64().unwrap() as f32).collect::<Vec<_>>())
    }

    #[test]
    fn a_loose_part_is_an_error_with_its_fix_and_joining_it_clears_it() {
        let loose = "part base box size:2,0.5,2\npart lamp sphere r:0.3 at:0,2,0";
        let found = errors(&session(loose));
        assert!(found.len() == 1 && found[0].contains("\"lamp\"") && found[0].contains("fix:"), "{found:?}");
        assert_eq!(errors(&session("part base box size:2,0.5,2\npart lamp sphere r:0.3 on:base")), [] as [&str; 0]);
        assert_eq!(errors(&session(&format!("{loose} floating:true"))), [] as [&str; 0]);
    }

    /// Teeth that pass through each other are the one fault a learner sees at once in a gear train.
    #[test]
    fn meshed_gears_never_cross_teeth_through_a_whole_turn() {
        let s = session("part big gear teeth:24 r:1.2 h:0.3\npart small gear teeth:12 r:0.6 h:0.3 at:1,0,1\nturn big\nmesh small with:big");
        assert_eq!(errors(&s), [] as [&str; 0]);
        let json = scene(&s);
        let part = |i: usize| &json["parts"][i];
        let frames = |i: usize| part(i)["kinematic"]["frames"].as_array().unwrap().clone();
        let points = |i: usize| -> Vec<Vec3> {
            part(i)["positions"].as_array().unwrap().chunks(3).map(|c| vec3(&Value::from(c.to_vec()))).collect()
        };
        let pose = |f: &Value, p: Vec3| {
            let q: Vec<f32> = f.as_array().unwrap()[3..].iter().map(|n| n.as_f64().unwrap() as f32).collect();
            Quat::from_slice(&q) * p + vec3(f)
        };
        // The outline of a solid gear is its first ring of corners, four to a tooth.
        let outline = |i: usize, teeth: usize| points(i)[..teeth * 4].to_vec();
        let (big, small) = (outline(0, 24), outline(1, 12));
        let center = small.iter().sum::<Vec3>() / small.len() as f32;
        // How deep `p` is inside the outline seen from above; 0 outside it.
        let depth = |shape: &[Vec3], p: Vec3| -> f32 {
            let (mut inside, mut near) = (false, f32::MAX);
            for (i, a) in shape.iter().enumerate() {
                let b = shape[(i + 1) % shape.len()];
                if (a.z > p.z) != (b.z > p.z) && p.x < a.x + (b.x - a.x) * (p.z - a.z) / (b.z - a.z) {
                    inside = !inside;
                }
                let (edge, to) = ((b - *a).with_y(0.0), (p - *a).with_y(0.0));
                near = near.min((to - edge * (to.dot(edge) / edge.length_squared()).clamp(0.0, 1.0)).length());
            }
            if inside { near } else { 0.0 }
        };
        // Twice as many teeth, so half the speed and half the frames.
        let (driver, driven) = (frames(0), frames(1));
        assert_eq!(driven.len() - 1, 2 * (driver.len() - 1));
        let deepest = driver
            .iter()
            .zip(driven.iter().step_by(2))
            .map(|(a, b)| {
                let (big, small): (Vec<Vec3>, Vec<Vec3>) =
                    (big.iter().map(|p| pose(a, *p)).collect(), small.iter().map(|p| pose(b, *p)).collect());
                let into_big = small.iter().map(|p| depth(&big, *p)).fold(0.0, f32::max);
                big.iter().map(|p| depth(&small, *p)).fold(into_big, f32::max)
            })
            .fold(0.0, f32::max);
        // A tooth here is 0.18 tall.
        assert!(deepest < 0.02, "teeth cross by {deepest}");
        assert!((center.with_y(0.0).length() - 1.8).abs() < 0.02, "pitch circles touch");
    }

    #[test]
    fn a_page_saves_only_the_scene_that_was_kept_and_replays_to_it() {
        let s = session("shell case cylinder r:1 h:2 wall:0.1\npart rotor cylinder r:0.6 h:1.2\npart shaft cylinder r:0.12 h:3\nturn rotor,shaft");
        let embeds = |log: &[crate::session::StageDelta]| {
            log.iter().flat_map(|d| &d.ops).filter(|op| matches!(op, Op::Embed { .. })).count()
        };
        let saved = crate::page::saved_log(&s);
        assert!(embeds(s.log()) > 1, "streamed line by line");
        assert_eq!(embeds(&saved), 1);
        assert_eq!(saved.len(), s.log().len(), "no gap in the sequence");
        assert_eq!(saved.last().unwrap().ops, s.log().last().unwrap().ops);
    }

    #[test]
    fn a_crank_moves_its_piston_and_mistakes_are_explained() {
        let s = session("part wheel cylinder r:0.5 h:0.2 axis:z\npart arm box size:0.15,1.2,0.15 at:0,1,0.1\npart head cylinder r:0.35 h:0.4 at:0,1.7,0.1\ncrank wheel rod:arm piston:head throw:0.35");
        assert_eq!(errors(&s), [] as [&str; 0]);
        let frames = scene(&s)["parts"][2]["kinematic"]["frames"].as_array().unwrap().clone();
        let y = |i: usize| frames[i][1].as_f64().unwrap();
        assert!((y(0) - y(frames.len() - 1)).abs() < 1e-3 && (y(frames.len() / 2) - y(0)).abs() > 0.6, "{} {}", y(0), y(frames.len() / 2));
        for (bad, says) in [
            ("part a blob r:1", "No shape"),
            ("part a box size:huge", "size:huge"),
            ("turn ghost", "ghost"),
            ("part a box\npart b box\nmesh a with:b", "gear"),
            ("part a box\nlook neon", "technical"),
        ] {
            let found = errors(&session(bad));
            assert!(found.iter().any(|m| m.contains(says)), "{bad}: {found:?}");
        }
    }
}
