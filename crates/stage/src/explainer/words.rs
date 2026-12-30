//! Words of an explainer line: statements, points, options, and the 3D thing a kind names.
use std::collections::BTreeMap;

use render::glam::DVec3;
use render::motion::{Flow, Prim3D, Zone};

/// A word of a statement, and whether it was in quotes.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Tok {
    pub text: String,
    pub quoted: bool,
}

/// Cuts a line into statements at `;`, `{` and `}`, each a list of words. Quotes and brackets
/// hold what is inside them together. A `#` standing alone outside them starts a comment.
pub(super) fn statements(line: &str) -> Vec<Vec<Tok>> {
    let line = line.replace(['“', '”'], "\"").replace(['‘', '’'], "'").replace('→', "->").replace("-->", "->").replace("=>", "->");
    let mut out: Vec<Vec<Tok>> = vec![Vec::new()];
    let (mut word, mut quoted, mut in_quotes, mut depth) = (String::new(), false, false, 0usize);
    let mut chars = line.chars().peekable();
    let flush = |word: &mut String, quoted: &mut bool, out: &mut Vec<Vec<Tok>>| {
        if !word.is_empty() || *quoted {
            if let Some(last) = out.last_mut() {
                last.push(Tok { text: std::mem::take(word), quoted: *quoted });
            }
            *quoted = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes && chars.peek() == Some(&'"') => word.extend(chars.next()),
            '"' => {
                // `key:"value"` stays one option.
                if in_quotes {
                    in_quotes = false;
                    flush(&mut word, &mut quoted, &mut out);
                } else {
                    in_quotes = true;
                    if !word.ends_with(':') {
                        flush(&mut word, &mut quoted, &mut out);
                        quoted = true;
                    }
                }
            }
            _ if in_quotes => word.push(c),
            '#' if word.is_empty() && depth == 0 && chars.peek().is_none_or(|n| n.is_whitespace()) => break,
            '(' | '[' => {
                depth += 1;
                word.push('(');
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                word.push(')');
            }
            ';' | '{' | '}' if depth == 0 => {
                flush(&mut word, &mut quoted, &mut out);
                if c != ';' {
                    out.push(vec![Tok { text: c.to_string(), quoted: false }]);
                }
                out.push(Vec::new());
            }
            c if c.is_whitespace() && depth == 0 => flush(&mut word, &mut quoted, &mut out),
            ',' if depth == 0 && chars.peek().is_none_or(|n| n.is_whitespace()) => flush(&mut word, &mut quoted, &mut out),
            c if c.is_whitespace() => {}
            c => word.push(c),
        }
    }
    flush(&mut word, &mut quoted, &mut out);
    out.retain(|s| !s.is_empty());
    out
}

pub(super) fn zone_word(raw: &str) -> Option<Zone> {
    Some(match raw.to_ascii_lowercase().as_str() {
        "title" => Zone::Title,
        "top" | "above" => Zone::Top,
        "left" => Zone::Left,
        "center" | "centre" | "middle" => Zone::Center,
        "right" => Zone::Right,
        "bottom" | "below" => Zone::Bottom,
        _ => return None,
    })
}

pub(super) fn flow_word(raw: &str) -> Option<Flow> {
    Some(match raw.to_ascii_lowercase().as_str() {
        "row" | "horizontal" => Flow::Row,
        "column" | "col" | "vertical" | "stack" => Flow::Column,
        "grid" => Flow::Grid,
        _ => return None,
    })
}

pub(super) fn number(raw: &str) -> Option<f64> {
    raw.trim().trim_end_matches('s').parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(-1e4, 1e4))
}

/// `(x,y,z)`, `x,y,z` or `x,y`.
pub(super) fn point(raw: &str) -> Option<DVec3> {
    let v: Vec<f64> = raw.trim_start_matches('(').trim_end_matches(')').split(',').map(number).collect::<Option<_>>()?;
    match v[..] {
        [x, y] => Some(DVec3::new(x, y, 0.0)),
        [x, y, z] => Some(DVec3::new(x, y, z)),
        _ => None,
    }
}

/// `key:value` with a plain key, outside quotes.
pub(super) fn option(tok: &Tok) -> Option<(&str, &str)> {
    let (key, value) = tok.text.split_once(':')?;
    (!tok.quoted && !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') && !value.is_empty())
        .then_some((key, value))
}

/// A name made from a label: `The Sun` is `the-sun`.
pub(super) fn slug(text: &str) -> String {
    let dashed: String = text.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    dashed.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-").chars().take(32).collect()
}

pub(super) fn solid_word(kind: &str) -> Option<&'static str> {
    let bare = kind.strip_prefix("3d-").or_else(|| kind.strip_suffix("3d")).unwrap_or(kind);
    ["axes", "vector", "sphere", "cone", "cylinder", "plane", "curve", "surface", "grid"]
        .into_iter()
        .find(|k| *k == bare || (bare == "floor" && *k == "grid"))
}

/// Builds a 3D primitive from the words after its kind.
pub(super) fn solid(kind: &str, shape: Option<&str>, points: &[DVec3], opts: &BTreeMap<&str, &str>) -> Prim3D {
    let num = |keys: &[&str], usual: f64| keys.iter().find_map(|k| opts.get(k).and_then(|v| number(v))).unwrap_or(usual);
    let at = |i: usize, usual: DVec3| points.get(i).copied().unwrap_or(usual);
    let r = num(&["r", "radius"], 1.0).abs().clamp(0.05, 100.0);
    match kind {
        "axes" => Prim3D::Axes3D { len: num(&["len", "size"], 0.0).clamp(0.0, 100.0) },
        "vector" => {
            let (from, to) = match points {
                [] => (DVec3::ZERO, DVec3::ONE),
                [to] => (DVec3::ZERO, *to),
                [from, to, ..] => (*from, *to),
            };
            Prim3D::Vector3D { from, to }
        }
        "sphere" => Prim3D::Sphere3D { center: at(0, DVec3::ZERO), radius: r },
        "cone" => {
            let base = at(0, DVec3::ZERO);
            Prim3D::Cone3D { base, apex: at(1, base + DVec3::Z * num(&["h", "height"], 2.0)), radius: r }
        }
        "cylinder" => {
            let from = at(0, DVec3::ZERO);
            let radius = num(&["r", "radius"], 0.6).abs().clamp(0.05, 100.0);
            Prim3D::Cylinder3D { from, to: at(1, from + DVec3::Z * num(&["h", "height"], 2.0)), radius }
        }
        "plane" => {
            let normal = opts.get("normal").and_then(|v| point(v)).unwrap_or_else(|| at(1, DVec3::Z));
            Prim3D::Plane3D { center: at(0, DVec3::ZERO), normal, half: num(&["size", "half"], 1.5).abs() }
        }
        "curve" => {
            let tau = std::f64::consts::TAU;
            let origin = at(0, DVec3::ZERO);
            match shape.unwrap_or("helix") {
                "circle" => Prim3D::curve(|t| origin + DVec3::new(t.cos(), t.sin(), 0.0) * r, 0.0, tau, 64),
                "sine" | "wave" => Prim3D::curve(|t| origin + DVec3::new(t / 3.0, 0.0, t.sin()) * r, -tau, tau, 96),
                "parabola" => Prim3D::curve(|t| origin + DVec3::new(t, 0.0, t * t) * r, -1.4, 1.4, 48),
                _ => Prim3D::curve(|t| origin + DVec3::new(t.cos(), t.sin(), t / tau * 0.8) * r, 0.0, 2.5 * tau, 120),
            }
        }
        "surface" => {
            let origin = at(0, DVec3::ZERO);
            let height: fn(f64, f64) -> f64 = match shape.unwrap_or("saddle") {
                "paraboloid" | "bowl" => |x, y| 0.6 * (x * x + y * y),
                "wave" | "ripple" => |x, y| 0.4 * (2.5 * x.hypot(y)).cos(),
                "dome" => |x, y| (2.0 - x * x - y * y).max(0.0).sqrt(),
                _ => |x, y| 0.6 * (x * x - y * y),
            };
            Prim3D::surface(|x, y| origin + DVec3::new(x, y, height(x, y)) * r, (-1.2, 1.2), (-1.2, 1.2), 6)
        }
        _ => Prim3D::Grid3D { half: num(&["size", "half"], 2.0).abs().clamp(0.1, 100.0), step: num(&["step"], 0.5).abs() },
    }
}
