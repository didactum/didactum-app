//! The scene at one moment: where everything is, and a hash that says whether anything changed.
use super::ik::{solve_two_bone, Limb};
use super::scene::{Anchor, Element, Reach, Scene, Shape};
use super::tracks::{prop, Swatch, Value, PROPERTY_COUNT};

/// Below this a thing cannot be seen.
pub const SEEN: f64 = 0.05;

/// One element at one moment, in view units.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedElement<'a> {
    pub element: &'a Element,
    /// Position after parents, copies and paths.
    pub pos: [f64; 2],
    /// Where a line or arrow ends.
    pub end: [f64; 2],
    pub rotate: f64,
    pub limb: Option<Limb>,
    /// One per row of the property registry, already clamped.
    pub values: [Value; PROPERTY_COUNT],
}

#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedFrame<'a> {
    pub secs: f64,
    pub elements: Vec<EvaluatedElement<'a>>,
    /// The same picture always hashes the same.
    pub hash: u64,
}

/// Everything at `secs` into the scene. A pure function: the same scene and moment give the same
/// numbers and the same hash.
pub fn eval_frame(scene: &Scene, secs: f64) -> EvaluatedFrame<'_> {
    let secs = if secs.is_finite() { secs.clamp(0.0, scene.secs) } else { 0.0 };
    let elements: Vec<EvaluatedElement<'_>> = scene.elements.iter().map(|e| eval_element(scene, e, secs)).collect();
    let mut hash = Fnv::new();
    for element in &elements {
        element.write_hash(&mut hash);
    }
    EvaluatedFrame { secs, elements, hash: hash.0 }
}

/// Where `element` is, following what it is placed on.
fn position(scene: &Scene, element: &Element, secs: f64) -> [f64; 2] {
    let t = secs - element.delay;
    let mut pos = element.tracks[prop::POS].at(t).point();
    for (axis, row) in [(0, prop::X), (1, prop::Y)] {
        if !element.tracks[row].spans.is_empty() {
            pos[axis] = element.tracks[row].at(t).number();
        }
    }
    let base = element.parent.map_or([0.0; 2], |i| position(scene, &scene.elements[i], secs));
    [pos[0] + element.offset[0] + base[0], pos[1] + element.offset[1] + base[1]]
}

pub(crate) fn eval_element<'a>(scene: &'a Scene, element: &'a Element, secs: f64) -> EvaluatedElement<'a> {
    let t = secs - element.delay;
    let values: [Value; PROPERTY_COUNT] =
        std::array::from_fn(|i| super::tracks::PROPERTIES[i].clamp(element.tracks[i].at(t)));
    let pos = position(scene, element, secs);
    let base = element.parent.map_or([0.0; 2], |i| position(scene, &scene.elements[i], secs));
    let end = values[prop::END].point();
    let limb = match (&element.shape, element.reach) {
        (Shape::Limb { bones, pole, .. }, Some(reach)) => {
            let target = match reach {
                Reach::Point(p) => p,
                Reach::Element(i) => position(scene, &scene.elements[i], secs),
            };
            Some(solve_two_bone(pos, target, bones[0], bones[1], *pole))
        }
        _ => None,
    };
    EvaluatedElement {
        element,
        pos,
        end: [end[0] + element.offset[0] + base[0], end[1] + element.offset[1] + base[1]],
        rotate: values[prop::ROTATE].number() + element.tracks[prop::POS].heading(t) + element.facing,
        limb,
        values,
    }
}

impl EvaluatedElement<'_> {
    pub fn number(&self, row: usize) -> f64 {
        self.values[row].number()
    }

    /// How much of it shows, `0..=1`.
    pub fn visibility(&self) -> f64 {
        let drawn = match self.element.shape {
            Shape::Limb { .. } => f64::from(self.limb.is_some()),
            Shape::Line { .. } | Shape::Path(_) if self.number(prop::DRAW) < 0.01 => 0.0,
            _ => 1.0,
        };
        let painted = [prop::FILL, prop::STROKE].iter().any(|row| {
            let p = self.values[*row].paint();
            (p.from != Swatch::None && p.mix < 1.0) || (p.to != Swatch::None && p.mix > 0.0)
        });
        if self.number(prop::SCALE) < 0.02 || !painted { 0.0 } else { self.number(prop::OPACITY) * drawn }
    }

    /// The box it covers, as `[left, top, right, bottom]`. Text is measured by its characters.
    pub fn bounds(&self) -> [f64; 4] {
        let scale = self.number(prop::SCALE);
        let around = |points: &[[f64; 2]], pad: f64| {
            let fold = |axis: usize, pick: fn(f64, f64) -> f64, start: f64| points.iter().map(|p| p[axis]).fold(start, pick);
            [
                fold(0, f64::min, f64::INFINITY) - pad,
                fold(1, f64::min, f64::INFINITY) - pad,
                fold(0, f64::max, f64::NEG_INFINITY) + pad,
                fold(1, f64::max, f64::NEG_INFINITY) + pad,
            ]
        };
        // The box `[x0, y0, x1, y1]` about the position, turned and scaled with the element.
        let turned = |[x0, y0, x1, y1]: [f64; 4]| {
            let (sin, cos) = self.rotate.to_radians().sin_cos();
            let place = |x: f64, y: f64| {
                [self.pos[0] + scale * (x * cos - y * sin), self.pos[1] + scale * (x * sin + y * cos)]
            };
            around(&[place(x0, y0), place(x1, y0), place(x1, y1), place(x0, y1)], 0.0)
        };
        match &self.element.shape {
            Shape::Circle => around(&[self.pos], self.number(prop::R) * scale),
            Shape::Rect { .. } => {
                let (w, h) = (self.number(prop::W) * 0.5, self.number(prop::H) * 0.5);
                turned([-w, -h, w, h])
            }
            Shape::Text { text, anchor } => {
                let size = self.number(prop::SIZE);
                let width = text_width(text) * size;
                let left = match anchor {
                    Anchor::Start => 0.0,
                    Anchor::Middle => -width * 0.5,
                    Anchor::End => -width,
                };
                turned([left, -size * 0.55, left + width, size * 0.55])
            }
            Shape::Line { .. } => around(&[self.pos, self.end], self.number(prop::WEIGHT) * 0.5),
            Shape::Path(_) => {
                let [w, h] = self.element.half;
                turned([-w, -h, w, h])
            }
            Shape::Limb { .. } => {
                let limb = self.limb.unwrap_or(Limb { joint: self.pos, tip: self.pos });
                around(&[self.pos, limb.joint, limb.tip], self.number(prop::WEIGHT) * 0.5)
            }
        }
    }

    fn write_hash(&self, hash: &mut Fnv) {
        if self.visibility() < 1e-3 {
            hash.write(u64::MAX);
            return;
        }
        for v in [self.pos[0], self.pos[1], self.end[0], self.end[1], self.rotate] {
            hash.number(v);
        }
        if let Some(limb) = self.limb {
            limb.joint.iter().chain(&limb.tip).for_each(|v| hash.number(*v));
        }
        for (row, value) in self.values.iter().enumerate() {
            match value {
                // The position is hashed as placed.
                Value::Vec2(_) => {}
                _ if matches!(row, prop::X | prop::Y | prop::ROTATE) => {}
                Value::Scalar(v) | Value::Angle(v) | Value::Opacity(v) => hash.number(*v),
                Value::Color(p) => {
                    for swatch in [p.from, p.to] {
                        hash.write(match swatch {
                            Swatch::None => 0,
                            Swatch::Token(at) => 1 + at as u64,
                            Swatch::Rgb([r, g, b]) => 1 << 32 | u64::from(r) << 16 | u64::from(g) << 8 | u64::from(b),
                        });
                    }
                    hash.number(p.mix);
                }
            }
        }
    }
}

/// How wide text runs, in ems. Wide scripts take a full em a character.
pub fn text_width(text: &str) -> f64 {
    text.chars()
        .map(|c| match c {
            '\u{0300}'..='\u{036f}' | '\u{200b}'..='\u{200f}' => 0.0,
            'i' | 'l' | 'j' | 't' | 'f' | 'r' | 'I' | ' ' | '.' | ',' | '\'' | ':' | ';' | '|' | '!' | '(' | ')' => 0.31,
            'm' | 'w' | 'M' | 'W' => 0.86,
            'A'..='Z' => 0.67,
            c if (c as u32) >= 0x2e80 => 1.0,
            _ => 0.54,
        })
        .sum()
}

/// FNV-1a over numbers held to a ten-thousandth, so rounding noise never reads as a change.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, word: u64) {
        for byte in word.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn number(&mut self, v: f64) {
        self.write((v * 1e4).round() as i64 as u64);
    }
}
