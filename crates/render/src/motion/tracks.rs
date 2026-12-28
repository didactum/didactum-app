//! The property registry, typed values, and the keyframe tracks that carry one to the next.
//! Names are data: a new animatable property is a row in [`PROPERTIES`].
use std::sync::Arc;

use super::easing::Easing;
use super::path::PathTable;

/// The theme's colours, as `(token, light, dark)`. A token follows the learner's theme; the two
/// colours are what the checks measure it as (`runtime/src/kit.css`, Parchment and Chalkboard).
pub const TOKENS: &[(&str, [u8; 3], [u8; 3])] = &[
    ("fg", [0x15, 0x25, 0x1f], [0xf5, 0xf1, 0xe8]),
    ("muted", [0x44, 0x52, 0x4b], [0xbc, 0xc7, 0xbd]),
    ("accent", [0x5f, 0x45, 0x30], [0xf7, 0xd1, 0x6c]),
    ("on-accent", [0xf5, 0xf1, 0xe8], [0x15, 0x25, 0x1f]),
    ("surface", [0xff, 0xfd, 0xf7], [0x1d, 0x31, 0x2a]),
    ("bg", [0xf5, 0xf1, 0xe8], [0x15, 0x25, 0x1f]),
    ("line", [0xd8, 0xcf, 0xbd], [0x3a, 0x4f, 0x46]),
    ("good", [0x16, 0x5a, 0x2a], [0x9b, 0xd9, 0xa4]),
    ("bad", [0x8f, 0x2a, 0x16], [0xf7, 0xb3, 0xa2]),
];

/// One flat colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swatch {
    None,
    /// Index into [`TOKENS`].
    Token(usize),
    Rgb([u8; 3]),
}

impl Swatch {
    pub const FG: Self = Self::Token(0);
    pub const ACCENT: Self = Self::Token(2);

    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase();
        if raw == "none" || raw == "transparent" {
            return Some(Self::None);
        }
        let name = raw.trim_start_matches("--dk-");
        if let Some(at) = TOKENS.iter().position(|(token, ..)| *token == name) {
            return Some(Self::Token(at));
        }
        let hex = raw.strip_prefix('#')?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |s: &str| u8::from_str_radix(s, 16).ok();
        match hex.len() {
            3 => {
                let wide: Vec<u8> = hex.chars().filter_map(|c| byte(&format!("{c}{c}"))).collect();
                Some(Self::Rgb([wide[0], wide[1], wide[2]]))
            }
            6 => Some(Self::Rgb([byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?])),
            _ => None,
        }
    }

    /// What the player paints: a token's name, a hex colour or `none`.
    pub fn name(self) -> String {
        match self {
            Self::None => "none".to_string(),
            Self::Token(at) => TOKENS[at].0.to_string(),
            Self::Rgb([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }

    pub fn rgb(self, dark: bool) -> Option<[u8; 3]> {
        match self {
            Self::None => None,
            Self::Token(at) => Some(if dark { TOKENS[at].2 } else { TOKENS[at].1 }),
            Self::Rgb(rgb) => Some(rgb),
        }
    }
}

/// `to` laid over `from` by `mix`. A theme colour has no number to blend until it is painted, so
/// a colour between two keys keeps both ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paint {
    pub from: Swatch,
    pub to: Swatch,
    pub mix: f64,
}

impl Paint {
    pub const fn flat(swatch: Swatch) -> Self {
        Self { from: swatch, to: swatch, mix: 0.0 }
    }

    /// The end this paint is nearest to.
    fn nearest(self) -> Swatch {
        if self.mix < 0.5 { self.from } else { self.to }
    }
}

/// A value on a track. Keys of one track always hold the same kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Scalar(f64),
    Vec2([f64; 2]),
    Color(Paint),
    /// Degrees, clockwise. Eased as written: `0->720` is two turns.
    Angle(f64),
    Opacity(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Scalar,
    Vec2,
    Color,
    Angle,
    Opacity,
}

impl Kind {
    /// Reads `raw` as this kind of value.
    pub fn parse(self, raw: &str) -> Option<Value> {
        let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
        Some(match self {
            Self::Scalar => Value::Scalar(number(raw)?),
            Self::Angle => Value::Angle(number(raw.trim().trim_end_matches("deg").trim_end_matches('°'))?),
            Self::Opacity => Value::Opacity(number(raw)?),
            Self::Color => Value::Color(Paint::flat(Swatch::parse(raw)?)),
            Self::Vec2 => {
                let (x, y) = raw.split_once(',')?;
                Value::Vec2([number(x)?, number(y)?])
            }
        })
    }

    pub fn example(self) -> &'static str {
        match self {
            Self::Scalar => "24",
            Self::Vec2 => "240,120",
            Self::Color => "accent",
            Self::Angle => "90",
            Self::Opacity => "0->1",
        }
    }
}

impl Value {
    pub fn number(self) -> f64 {
        match self {
            Self::Scalar(v) | Self::Angle(v) | Self::Opacity(v) => v,
            Self::Vec2(_) | Self::Color(_) => 0.0,
        }
    }

    pub fn point(self) -> [f64; 2] {
        if let Self::Vec2(p) = self { p } else { [0.0; 2] }
    }

    pub fn paint(self) -> Paint {
        if let Self::Color(p) = self { p } else { Paint::flat(Swatch::None) }
    }

    /// `u` of the way to `to`, in value space. `u` may pass 1 when a spring overshoots.
    pub fn lerp(self, to: Self, u: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * u;
        match (self, to) {
            (Self::Scalar(a), Self::Scalar(b)) => Self::Scalar(mix(a, b)),
            (Self::Angle(a), Self::Angle(b)) => Self::Angle(mix(a, b)),
            (Self::Opacity(a), Self::Opacity(b)) => Self::Opacity(mix(a, b)),
            (Self::Vec2(a), Self::Vec2(b)) => Self::Vec2([mix(a[0], b[0]), mix(a[1], b[1])]),
            (Self::Color(a), Self::Color(b)) => {
                Self::Color(Paint { from: a.nearest(), to: b.nearest(), mix: u.clamp(0.0, 1.0) })
            }
            _ => to,
        }
    }
}

/// One animatable property.
#[derive(Debug, Clone, Copy)]
pub struct Property {
    pub name: &'static str,
    /// Other spellings an author may use.
    pub aliases: &'static [&'static str],
    pub kind: Kind,
    /// The value when nothing sets it. Colours and sizes also depend on the shape.
    pub rest: f64,
    pub range: (f64, f64),
}

/// How far off the view a thing may be placed.
const PLACE: (f64, f64) = (-4000.0, 4000.0);

const fn property(name: &'static str, aliases: &'static [&'static str], kind: Kind, rest: f64, range: (f64, f64)) -> Property {
    Property { name, aliases, kind, rest, range }
}

pub const PROPERTIES: [Property; 15] = [
    property("pos", &["position", "xy", "at", "move"], Kind::Vec2, 0.0, PLACE),
    property("x", &[], Kind::Scalar, 0.0, PLACE),
    property("y", &[], Kind::Scalar, 0.0, PLACE),
    property("end", &["tip", "to"], Kind::Vec2, 0.0, PLACE),
    property("rotate", &["angle", "rot", "turn", "rotation"], Kind::Angle, 0.0, (-36000.0, 36000.0)),
    property("scale", &["zoom"], Kind::Scalar, 1.0, (0.0, 20.0)),
    property("opacity", &["alpha", "fade"], Kind::Opacity, 1.0, (0.0, 1.0)),
    property("draw", &["trace", "reveal"], Kind::Scalar, 1.0, (0.0, 1.0)),
    property("r", &["radius"], Kind::Scalar, 12.0, (0.0, 1000.0)),
    property("w", &["width"], Kind::Scalar, 60.0, (0.0, 4000.0)),
    property("h", &["height"], Kind::Scalar, 40.0, (0.0, 4000.0)),
    property("size", &["font", "font-size"], Kind::Scalar, 16.0, (1.0, 200.0)),
    property("weight", &["thickness", "sw", "stroke-width"], Kind::Scalar, 3.0, (0.0, 60.0)),
    property("fill", &[], Kind::Color, 0.0, (0.0, 0.0)),
    property("stroke", &[], Kind::Color, 0.0, (0.0, 0.0)),
];

pub const PROPERTY_COUNT: usize = PROPERTIES.len();

/// Rows of [`PROPERTIES`] the geometry reads by name.
pub mod prop {
    pub const POS: usize = 0;
    pub const X: usize = 1;
    pub const Y: usize = 2;
    pub const END: usize = 3;
    pub const ROTATE: usize = 4;
    pub const SCALE: usize = 5;
    pub const OPACITY: usize = 6;
    pub const DRAW: usize = 7;
    pub const R: usize = 8;
    pub const W: usize = 9;
    pub const H: usize = 10;
    pub const SIZE: usize = 11;
    pub const WEIGHT: usize = 12;
    pub const FILL: usize = 13;
    pub const STROKE: usize = 14;
}

/// The row a name stands for.
pub fn property_index(name: &str) -> Option<usize> {
    let name = name.trim();
    PROPERTIES
        .iter()
        .position(|p| p.name.eq_ignore_ascii_case(name) || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
}

impl Property {
    pub fn clamp(&self, value: Value) -> Value {
        let (lo, hi) = self.range;
        match value {
            Value::Scalar(v) => Value::Scalar(v.clamp(lo, hi)),
            Value::Angle(v) => Value::Angle(v.clamp(lo, hi)),
            Value::Opacity(v) => Value::Opacity(v.clamp(lo, hi)),
            Value::Vec2([x, y]) => Value::Vec2([x.clamp(lo, hi), y.clamp(lo, hi)]),
            Value::Color(_) => value,
        }
    }

    pub fn resting(&self) -> Value {
        match self.kind {
            Kind::Scalar => Value::Scalar(self.rest),
            Kind::Vec2 => Value::Vec2([self.rest; 2]),
            Kind::Color => Value::Color(Paint::flat(Swatch::None)),
            Kind::Angle => Value::Angle(self.rest),
            Kind::Opacity => Value::Opacity(self.rest),
        }
    }
}

/// A span that rides a path instead of crossing straight over.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub table: Arc<PathTable>,
    /// How far along the path it starts and ends, `0..=1`.
    pub from: f64,
    pub to: f64,
    /// Whether what rides it turns to face the way it goes.
    pub heading: bool,
}

/// From one key to the next. A span of no length is a cut.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
    pub from: Value,
    pub to: Value,
    pub ease: Easing,
    pub route: Option<Route>,
}

impl Span {
    pub fn is_cut(&self) -> bool {
        self.end <= self.start
    }

    fn eased(&self, t: f64) -> f64 {
        if self.is_cut() || t >= self.end {
            return 1.0;
        }
        self.ease.at((t - self.start) / (self.end - self.start), self.end - self.start)
    }
}

/// One property over time. Spans are in time order and do not overlap; between them, and after
/// the last, the value holds. Before the first, it holds that span's first key.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub rest: Value,
    pub spans: Vec<Span>,
}

impl Track {
    pub fn still(rest: Value) -> Self {
        Self { rest, spans: Vec::new() }
    }

    fn span_at(&self, t: f64) -> Option<&Span> {
        self.spans[..self.spans.partition_point(|s| s.start <= t)].last()
    }

    pub fn at(&self, t: f64) -> Value {
        let Some(span) = self.span_at(t) else {
            return self.spans.first().filter(|s| !s.is_cut()).map_or(self.rest, |s| s.from);
        };
        let u = span.eased(t);
        match &span.route {
            Some(route) => Value::Vec2(route.table.point(route.from + (route.to - route.from) * u)),
            None if u == 1.0 => span.to,
            None => span.from.lerp(span.to, u),
        }
    }

    /// The turn a ridden path gives, in degrees. It lasts until another span takes over.
    pub fn heading(&self, t: f64) -> f64 {
        let span = self.span_at(t).or(self.spans.first());
        let Some((span, route)) = span.and_then(|s| Some((s, s.route.as_ref().filter(|r| r.heading)?))) else {
            return 0.0;
        };
        let u = if t <= span.start { 0.0 } else { span.eased(t) };
        let back = if route.to < route.from { 180.0 } else { 0.0 };
        route.table.heading(route.from + (route.to - route.from) * u) + back
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: f64, end: f64, from: f64, to: f64) -> Span {
        Span { start, end, from: Value::Scalar(from), to: Value::Scalar(to), ease: Easing::Linear, route: None }
    }

    #[test]
    fn a_track_holds_before_between_and_after_its_keys_and_cuts_at_once() {
        let track = Track {
            rest: Value::Scalar(9.0),
            spans: vec![span(1.0, 2.0, 0.0, 10.0), span(3.0, 3.0, 10.0, 50.0)],
        };
        for (t, want) in [(0.0, 0.0), (1.5, 5.0), (2.0, 10.0), (2.999, 10.0), (3.0, 50.0), (9.0, 50.0)] {
            assert_eq!(track.at(t), Value::Scalar(want), "at {t}");
        }
    }

    #[test]
    fn values_ease_as_numbers_and_colours_keep_both_ends() {
        let mid = |kind: Kind, a: &str, b: &str| kind.parse(a).unwrap().lerp(kind.parse(b).unwrap(), 0.5);
        assert_eq!(mid(Kind::Vec2, "0,10", "100,30"), Value::Vec2([50.0, 20.0]));
        assert_eq!(mid(Kind::Angle, "0", "720"), Value::Angle(360.0));
        assert_eq!(mid(Kind::Opacity, "0", "1"), Value::Opacity(0.5));
        let blend = mid(Kind::Color, "accent", "#f00").paint();
        assert_eq!((blend.from, blend.to, blend.mix), (Swatch::ACCENT, Swatch::Rgb([255, 0, 0]), 0.5));
        for bad in ["#12", "#zzzzzz", "blurple", "url(#x)", ""] {
            assert_eq!(Swatch::parse(bad), None, "{bad}");
        }
        // Every row answers to its own name, and no spelling means two rows.
        let names: Vec<&str> = PROPERTIES.iter().flat_map(|p| [p.name].into_iter().chain(p.aliases.iter().copied())).collect();
        for (at, p) in PROPERTIES.iter().enumerate() {
            assert_eq!(property_index(p.name), Some(at));
        }
        assert_eq!(names.iter().collect::<std::collections::BTreeSet<_>>().len(), names.len());
    }
}
