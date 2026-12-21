//! Declarative 60 fps kinetic motion algebra & reactive canvas compiled to bounded JSON IR.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use crate::script::{option, words};
use serde::Serialize;
use std::collections::BTreeSet;

const MAX_PRIMITIVES: usize = 1200;
const MAX_TRAIL_GHOSTS: usize = 400;
const MAX_SHAPES_AND_REPEATS: usize = 24;
const MAX_SLIDERS: usize = 8;
const MAX_BARS: usize = 8;
const MAX_BAR_VALUES: usize = 64;
const MAX_BAR_STEPS: usize = 64;
const MAX_MOTIONS: usize = 64;
const MAX_REACTS: usize = 64;

const ALLOWED_SHAPES: &[&str] = &[
    "circle", "ellipse", "rect", "ring", "star", "polygon", "petal", "arc", "line", "wave", "text",
];
const ALLOWED_LAYOUTS: &[&str] = &["fan", "ring", "spiral", "row", "grid"];
const ALLOWED_MOTIONS: &[&str] = &[
    "spin",
    "pulse",
    "sway",
    "orbit",
    "fade",
    "flash",
    "bounce",
    "drift",
    "shift_color",
];
const ALLOWED_EASES: &[&str] = &["linear", "sine", "in_out", "bounce"];
const ALLOWED_BLENDS: &[&str] = &["normal", "screen", "multiply", "overlay", "difference", "lighter"];
const ALLOWED_DO_KINDS: &[&str] = &[
    "pulse", "spin", "sway", "scale", "drift", "flash", "angle", "spacing", "count",
];
const ALLOWED_BANDS: &[&str] = &["low", "mid", "high", "pitch"];
const ALLOWED_SOUNDS: &[&str] = &["bell", "pop", "kick", "snare", "hat", "clap"];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KineticDoc {
    version: u8,
    view: [f64; 2],
    bg: String,
    bpm: f64,
    grain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    readout: Option<String>,
    sliders: Vec<Slider>,
    shapes: Vec<Shape>,
    repeats: Vec<Repeat>,
    bars: Vec<Bars>,
    motions: Vec<Motion>,
    reacts: Vec<React>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Slider {
    name: String,
    min: f64,
    max: f64,
    value: f64,
    label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Shape {
    id: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    r: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sides: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    points: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inner: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thickness: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waves: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grad_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grad_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stroke: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sw: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    glow: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opacity: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Repeat {
    id: String,
    source: String,
    count: usize,
    layout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spacing: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cols: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    facing_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hue_from: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hue_to: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale_step: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    angle_deg: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bars {
    id: String,
    values: Vec<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    steps: Vec<Vec<f64>>,
    every: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    hue_from: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hue_to: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Motion {
    target: String,
    kind: String,
    every: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dx: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dy: Option<f64>,
    ease: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    stagger: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    one_by_one: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail_gap: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct React {
    target: String,
    on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    band: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    do_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    amount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<String>,
}

#[derive(Clone, Copy)]
enum RawEvery {
    Seconds(f64),
    Beats(f64),
}

impl RawEvery {
    fn to_seconds(self, bpm: f64) -> f64 {
        let secs = match self {
            Self::Seconds(s) => s,
            Self::Beats(b) => b * 60.0 / bpm.max(20.0),
        };
        if secs.is_finite() {
            secs.clamp(0.05, 120.0)
        } else {
            4.0
        }
    }
}

fn parse_clamped_f64(raw: &str, lo: f64, hi: f64) -> Option<f64> {
    let v = raw.trim().parse::<f64>().ok()?;
    v.is_finite().then(|| v.clamp(lo, hi))
}

fn parse_clamped_u32(raw: &str, lo: u32, hi: u32) -> Option<u32> {
    let v = raw.trim().parse::<u32>().ok()?;
    Some(v.clamp(lo, hi))
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn is_safe_color(raw: &str) -> bool {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    !s.is_empty() && s.len() <= 24 && s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn parse_duration_seconds(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(ms) = s.strip_suffix("ms") {
        let v = ms.parse::<f64>().ok()?;
        return v.is_finite().then(|| (v / 1000.0).clamp(0.05, 120.0));
    }
    let num = s.strip_suffix('s').unwrap_or(&s);
    parse_clamped_f64(num, 0.05, 120.0)
}

fn parse_every(toks: &[String], default_secs: f64) -> RawEvery {
    if let Some(b) = option(toks, "beats").and_then(|v| parse_clamped_f64(v, 0.0625, 256.0)) {
        return RawEvery::Beats(b);
    }
    if let Some(ev) = option(toks, "every").and_then(parse_duration_seconds) {
        return RawEvery::Seconds(ev);
    }
    RawEvery::Seconds(default_secs)
}

fn is_valid_sound(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    if ALLOWED_SOUNDS.contains(&low.as_str()) {
        return true;
    }
    let mut chars = low.chars();
    let Some(letter) = chars.next() else {
        return false;
    };
    if !matches!(letter, 'a'..='g') {
        return false;
    }
    let rest: String = chars.collect();
    let octave = rest
        .strip_prefix('#')
        .or_else(|| rest.strip_prefix('b'))
        .unwrap_or(&rest);
    matches!(octave, "2" | "3" | "4" | "5" | "6")
}

/// Extract the first balanced `[...]` slice from `s`, returning `(bracket_json, remainder)`.
fn extract_bracket_slice(s: &str) -> Option<(&str, &str)> {
    let start = s.find('[')?;
    let mut depth = 0usize;
    for (rel, ch) in s[start..].char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = start + rel + 1;
                    return Some((&s[start..end], &s[end..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_num_array(raw: &str) -> Option<Vec<f64>> {
    let parsed: Vec<f64> = serde_json::from_str(raw.trim()).ok()?;
    let mut out = Vec::with_capacity(parsed.len().min(MAX_BAR_VALUES));
    for v in parsed.into_iter().take(MAX_BAR_VALUES) {
        if !v.is_finite() {
            return None;
        }
        out.push(v.clamp(-10_000.0, 10_000.0));
    }
    (!out.is_empty()).then_some(out)
}

fn parse_steps_payload(rest: &str) -> Option<Vec<Vec<f64>>> {
    let trimmed = rest.trim();
    if let Ok(matrix) = serde_json::from_str::<Vec<Vec<f64>>>(trimmed) {
        let mut steps = Vec::with_capacity(matrix.len().min(MAX_BAR_STEPS));
        for row in matrix.into_iter().take(MAX_BAR_STEPS) {
            let mut clean = Vec::with_capacity(row.len().min(MAX_BAR_VALUES));
            for v in row.into_iter().take(MAX_BAR_VALUES) {
                if !v.is_finite() {
                    return None;
                }
                clean.push(v.clamp(-10_000.0, 10_000.0));
            }
            if !clean.is_empty() {
                steps.push(clean);
            }
        }
        return (!steps.is_empty()).then_some(steps);
    }
    // Also accept arrow-delimited sequences: `[3,1,4] -> [1,3,4] -> [1,3,4]`.
    let mut steps = Vec::new();
    let mut cursor = trimmed;
    while let Some((slice, after)) = extract_bracket_slice(cursor) {
        if steps.len() >= MAX_BAR_STEPS {
            break;
        }
        if let Some(arr) = parse_num_array(slice) {
            steps.push(arr);
        }
        cursor = after;
    }
    (!steps.is_empty()).then_some(steps)
}

crate::form!(
    Kinetic,
    FormCard {
        id: "kinetic",
        senses: Senses::VISUAL
            .and(Senses::MOTION)
            .and(Senses::AUDIO)
            .and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Animate repeating shapes, phyllotaxis spirals, data bars, and audio- or slider-reactive motion at 60 fps.",
        keywords: &[
            "kinetic",
            "animation",
            "animate",
            "motion",
            "spiral",
            "phyllotaxis",
            "orbit",
            "bars",
            "reactive",
            "rhythm",
            "beat",
            "particle",
        ],
        syntax_hint: "bg theme|#HEX · view W H · bpm N · readout \"..\" · slider NAME MIN..MAX = VAL · shape ID KIND [r:.. fill:.. grad:#a->#b] · repeat ID SRC count:N layout:fan|ring|spiral|row|grid [angle:137.5] · bars ID [3,1,4] · motion ID KIND [every:4s stagger:.. trail:N] · react ID on:TRIGGER [do:.. sound:..]",
        example: "bg #080a14\nview 480 270\nbpm 120\nslider spread 4..18 = 10 label:\"Spread\"\nshape dot circle r:6 grad:#38bdf8->#a78bfa glow:8\nrepeat seeds dot count:96 layout:spiral spacing:10 hue_from:190 hue_to:310\nmotion seeds pulse every:4s to:1.28 ease:sine stagger:0.03\nreact seeds on:slider:spread do:scale amount:1.2",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut view = [480.0_f64, 270.0_f64];
        let mut bg = "#080a14".to_string();
        let mut bpm = 120.0_f64;
        let mut grain = false;
        let mut readout: Option<String> = None;
        let mut sliders: Vec<Slider> = Vec::new();
        let mut shapes: Vec<Shape> = Vec::new();
        let mut repeats: Vec<(u32, Repeat)> = Vec::new();
        let mut bars: Vec<(u32, RawEvery, Bars)> = Vec::new();
        let mut motions: Vec<(u32, RawEvery, Motion)> = Vec::new();
        let mut reacts: Vec<React> = Vec::new();
        let mut has_content = false;
        let mut preset_mode: Option<String> = None;
        let mut preset_count: usize = 180;
        let mut preset_spread: f64 = 6.2;
        let mut preset_pulse: f64 = 0.35;
        let mut preset_angle: Option<f64> = None;

        for (n, raw_line) in block.lines() {
            let toks = words(raw_line);
            let Some(verb) = toks.first().map(|s| s.to_ascii_lowercase()) else {
                continue;
            };
            match verb.as_str() {
                "bg" => {
                    let Some(color) = toks.get(1) else {
                        ir.warn(n, "bg expects a color or theme, e.g. bg theme or bg #080a14.");
                        continue;
                    };
                    if is_safe_color(color) {
                        bg = if color.eq_ignore_ascii_case("theme") {
                            "theme".to_string()
                        } else {
                            color.clone()
                        };
                        has_content = true;
                    } else {
                        ir.error(n, format!("Invalid bg color \"{color}\"."));
                    }
                }
                "readout" => {
                    let text = if toks.len() == 2 {
                        toks[1].clone()
                    } else if toks.len() > 2 {
                        toks[1..].join(" ")
                    } else {
                        String::new()
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        ir.warn(n, "readout expects text, e.g. readout \"Golden angle 137.5°\".");
                    } else {
                        readout = Some(trimmed.chars().take(160).collect());
                        has_content = true;
                    }
                }
                "view" => {
                    let (Some(w_s), Some(h_s)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "view expects width and height, e.g. view 480 270.");
                        continue;
                    };
                    match (parse_clamped_f64(w_s, 64.0, 2560.0), parse_clamped_f64(h_s, 64.0, 2560.0)) {
                        (Some(w), Some(h)) => {
                            view = [w, h];
                            has_content = true;
                        }
                        _ => ir.error(n, "view dimensions must be finite numbers."),
                    }
                }
                "bpm" => {
                    let Some(val) = toks.get(1).and_then(|v| parse_clamped_f64(v, 20.0, 300.0)) else {
                        ir.error(n, "bpm expects a finite number between 20 and 300.");
                        continue;
                    };
                    bpm = val;
                    has_content = true;
                }
                "grain" => {
                    let Some(flag) = toks.get(1).and_then(|v| parse_bool(v)) else {
                        ir.warn(n, "grain expects on or off.");
                        continue;
                    };
                    grain = flag;
                    has_content = true;
                }
                "slider" => {
                    if sliders.len() >= MAX_SLIDERS {
                        ir.warn(n, format!("Maximum {MAX_SLIDERS} sliders per @kinetic scene; skipped."));
                        continue;
                    }
                    let (Some(name), Some(range)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "slider syntax: slider NAME MIN..MAX = VAL [label:\"...\"].");
                        continue;
                    };
                    let Some((lo_s, hi_s)) = range.split_once("..") else {
                        ir.error(n, format!("slider \"{name}\" needs a MIN..MAX range."));
                        continue;
                    };
                    let (Some(mut lo), Some(mut hi)) = (
                        parse_clamped_f64(lo_s, -10_000.0, 10_000.0),
                        parse_clamped_f64(hi_s, -10_000.0, 10_000.0),
                    ) else {
                        ir.error(n, format!("slider \"{name}\" range bounds must be finite numbers."));
                        continue;
                    };
                    if lo > hi {
                        std::mem::swap(&mut lo, &mut hi);
                    }
                    if (hi - lo).abs() < 1e-6 {
                        ir.error(n, format!("slider \"{name}\" needs distinct min and max values."));
                        continue;
                    }
                    let raw_val = if toks.get(3).map(String::as_str) == Some("=") {
                        toks.get(4).map(String::as_str)
                    } else {
                        toks.get(3).and_then(|t| t.strip_prefix('='))
                    };
                    let value = raw_val
                        .and_then(|v| parse_clamped_f64(v, lo, hi))
                        .unwrap_or((lo + hi) * 0.5);
                    let label = option(&toks, "label").unwrap_or(name).to_string();
                    sliders.push(Slider { name: name.clone(), min: lo, max: hi, value, label });
                    has_content = true;
                }
                "shape" => {
                    if shapes.len() + repeats.len() >= MAX_SHAPES_AND_REPEATS {
                        ir.warn(
                            n,
                            format!("Maximum {MAX_SHAPES_AND_REPEATS} shapes/repeats per @kinetic scene; skipped."),
                        );
                        continue;
                    }
                    let (Some(id), Some(kind_raw)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "shape syntax: shape ID KIND [opts...].");
                        continue;
                    };
                    let kind = kind_raw.to_ascii_lowercase();
                    if !ALLOWED_SHAPES.contains(&kind.as_str()) {
                        ir.error(
                            n,
                            format!("Unknown shape kind \"{kind_raw}\". Use circle, ellipse, rect, ring, star, polygon, petal, arc, line, wave, or text."),
                        );
                        continue;
                    }
                    let (grad_from, grad_to) = match option(&toks, "grad") {
                        Some(spec) => match spec.split_once("->") {
                            Some((a, b)) if is_safe_color(a) && is_safe_color(b) => {
                                (Some(a.trim().to_string()), Some(b.trim().to_string()))
                            }
                            _ => {
                                ir.warn(n, format!("Invalid grad \"{spec}\"; use grad:#a->#b."));
                                (None, None)
                            }
                        },
                        None => (None, None),
                    };
                    let fill = option(&toks, "fill").and_then(|c| {
                        if is_safe_color(c) {
                            Some(c.to_string())
                        } else {
                            ir.warn(n, format!("Invalid fill color \"{c}\"."));
                            None
                        }
                    });
                    let stroke = option(&toks, "stroke").and_then(|c| {
                        if is_safe_color(c) {
                            Some(c.to_string())
                        } else {
                            ir.warn(n, format!("Invalid stroke color \"{c}\"."));
                            None
                        }
                    });
                    let blend = option(&toks, "blend").and_then(|b| {
                        let low = b.to_ascii_lowercase();
                        if ALLOWED_BLENDS.contains(&low.as_str()) {
                            Some(low)
                        } else {
                            ir.warn(n, format!("Unknown blend mode \"{b}\"."));
                            None
                        }
                    });
                    shapes.push(Shape {
                        id: id.clone(),
                        kind,
                        r: option(&toks, "r").and_then(|v| parse_clamped_f64(v, 0.0, 2000.0)),
                        w: option(&toks, "w").and_then(|v| parse_clamped_f64(v, 0.0, 4000.0)),
                        h: option(&toks, "h").and_then(|v| parse_clamped_f64(v, 0.0, 4000.0)),
                        sides: option(&toks, "sides").and_then(|v| parse_clamped_u32(v, 3, 64)),
                        points: option(&toks, "points").and_then(|v| parse_clamped_u32(v, 3, 64)),
                        inner: option(&toks, "inner").and_then(|v| parse_clamped_f64(v, 0.0, 2000.0)),
                        thickness: option(&toks, "thickness").and_then(|v| parse_clamped_f64(v, 0.1, 400.0)),
                        from_deg: option(&toks, "from")
                            .or_else(|| option(&toks, "from_deg"))
                            .and_then(|v| parse_clamped_f64(v, -720.0, 720.0)),
                        to_deg: option(&toks, "to")
                            .or_else(|| option(&toks, "to_deg"))
                            .and_then(|v| parse_clamped_f64(v, -720.0, 720.0)),
                        waves: option(&toks, "waves").and_then(|v| parse_clamped_u32(v, 1, 32)),
                        text: option(&toks, "text").map(|s| s.chars().take(120).collect()),
                        x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -4000.0, 4000.0)),
                        y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -4000.0, 4000.0)),
                        fill,
                        grad_from,
                        grad_to,
                        stroke,
                        sw: option(&toks, "sw").and_then(|v| parse_clamped_f64(v, 0.0, 64.0)),
                        glow: option(&toks, "glow").and_then(|v| parse_clamped_f64(v, 0.0, 100.0)),
                        blend,
                        opacity: option(&toks, "opacity").and_then(|v| parse_clamped_f64(v, 0.0, 1.0)),
                    });
                    has_content = true;
                }
                "repeat" => {
                    if shapes.len() + repeats.len() >= MAX_SHAPES_AND_REPEATS {
                        ir.warn(
                            n,
                            format!("Maximum {MAX_SHAPES_AND_REPEATS} shapes/repeats per @kinetic scene; skipped."),
                        );
                        continue;
                    }
                    let (Some(id), Some(source)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "repeat syntax: repeat ID SOURCE count:N layout:fan|ring|spiral|row|grid.");
                        continue;
                    };
                    let layout = option(&toks, "layout")
                        .unwrap_or("ring")
                        .to_ascii_lowercase();
                    if !ALLOWED_LAYOUTS.contains(&layout.as_str()) {
                        ir.error(n, format!("Unknown layout \"{layout}\". Use fan, ring, spiral, row, or grid."));
                        continue;
                    }
                    let count = option(&toks, "count")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(12)
                        .max(1);
                    let facing_out = option(&toks, "facing_out").and_then(parse_bool);
                    repeats.push((
                        n,
                        Repeat {
                            id: id.clone(),
                            source: source.clone(),
                            count,
                            layout,
                            radius: option(&toks, "radius").and_then(|v| parse_clamped_f64(v, 0.0, 2000.0)),
                            spacing: option(&toks, "spacing").and_then(|v| parse_clamped_f64(v, 0.0, 1000.0)),
                            gap: option(&toks, "gap").and_then(|v| parse_clamped_f64(v, 0.0, 1000.0)),
                            cols: option(&toks, "cols").and_then(|v| parse_clamped_u32(v, 1, 64)),
                            facing_out,
                            hue_from: option(&toks, "hue_from").and_then(|v| parse_clamped_f64(v, -360.0, 720.0)),
                            hue_to: option(&toks, "hue_to").and_then(|v| parse_clamped_f64(v, -360.0, 720.0)),
                            scale_step: option(&toks, "scale_step").and_then(|v| parse_clamped_f64(v, 0.1, 2.0)),
                            angle_deg: option(&toks, "angle")
                                .or_else(|| option(&toks, "angle_deg"))
                                .and_then(|v| parse_clamped_f64(v, -360.0, 360.0)),
                        },
                    ));
                    has_content = true;
                }
                "bars" => {
                    if bars.len() >= MAX_BARS {
                        ir.warn(n, format!("Maximum {MAX_BARS} bar groups per @kinetic scene; skipped."));
                        continue;
                    }
                    let Some(id) = toks.get(1) else {
                        ir.warn(n, "bars syntax: bars ID [3,1,4,1,5] [every:0.5s].");
                        continue;
                    };
                    let Some((arr_raw, after)) = extract_bracket_slice(raw_line) else {
                        ir.warn(n, format!("bars \"{id}\" expects a numeric array like [3,1,4,1,5]."));
                        continue;
                    };
                    let Some(values) = parse_num_array(arr_raw) else {
                        ir.error(n, format!("bars \"{id}\" contains invalid or non-finite values."));
                        continue;
                    };
                    let opt_toks = words(after);
                    let every = parse_every(&opt_toks, 0.6);
                    bars.push((
                        n,
                        every,
                        Bars {
                            id: id.clone(),
                            values,
                            steps: Vec::new(),
                            every: 0.6,
                            hue_from: option(&opt_toks, "hue_from").and_then(|v| parse_clamped_f64(v, -360.0, 720.0)),
                            hue_to: option(&opt_toks, "hue_to").and_then(|v| parse_clamped_f64(v, -360.0, 720.0)),
                        },
                    ));
                    has_content = true;
                }
                "steps" => {
                    let Some(id) = toks.get(1) else {
                        ir.warn(n, "steps syntax: steps BAR_ID [[3,1,4],[1,3,4]].");
                        continue;
                    };
                    let Some(after_verb) = raw_line.split_once(char::is_whitespace).map(|(_, r)| r.trim_start()) else {
                        continue;
                    };
                    let rest = after_verb
                        .split_once(char::is_whitespace)
                        .map(|(_, r)| r.trim_start())
                        .unwrap_or("");
                    let Some(parsed_steps) = parse_steps_payload(rest) else {
                        ir.error(n, format!("steps \"{id}\" expects [[...],[...]] or [a,b] -> [c,d]."));
                        continue;
                    };
                    if let Some((_, _, bar)) = bars.iter_mut().find(|(_, _, b)| &b.id == id) {
                        bar.steps = parsed_steps;
                    } else {
                        ir.warn(n, format!("steps references unknown bars id \"{id}\"."));
                    }
                    has_content = true;
                }
                "motion" => {
                    if motions.len() >= MAX_MOTIONS {
                        ir.warn(n, format!("Maximum {MAX_MOTIONS} motions per @kinetic scene; skipped."));
                        continue;
                    }
                    let (Some(target), Some(kind_raw)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "motion syntax: motion TARGET KIND [every:4s|beats:4].");
                        continue;
                    };
                    let kind = kind_raw.to_ascii_lowercase();
                    if !ALLOWED_MOTIONS.contains(&kind.as_str()) {
                        ir.error(n, format!("Unknown motion kind \"{kind_raw}\"."));
                        continue;
                    }
                    let ease = option(&toks, "ease")
                        .map(|e| e.to_ascii_lowercase())
                        .unwrap_or_else(|| "sine".to_string());
                    let ease = if ALLOWED_EASES.contains(&ease.as_str()) {
                        ease
                    } else {
                        ir.warn(n, format!("Unknown ease \"{ease}\"; using sine."));
                        "sine".to_string()
                    };
                    let mut stagger = None;
                    let mut one_by_one = toks.iter().any(|t| t.eq_ignore_ascii_case("one_by_one")).then_some(true);
                    if let Some(s) = option(&toks, "stagger") {
                        if s.eq_ignore_ascii_case("one_by_one") {
                            one_by_one = Some(true);
                        } else {
                            stagger = parse_clamped_f64(s, 0.0, 10.0);
                        }
                    }
                    let trail = option(&toks, "trail").and_then(|v| v.parse::<usize>().ok()).filter(|t| *t > 0);
                    let trail_gap = option(&toks, "gap")
                        .or_else(|| option(&toks, "trail_gap"))
                        .and_then(|v| parse_clamped_f64(v, 0.001, 2.0));
                    let every = parse_every(&toks, 4.0);
                    motions.push((
                        n,
                        every,
                        Motion {
                            target: target.clone(),
                            kind,
                            every: 4.0,
                            to: option(&toks, "to").and_then(|v| parse_clamped_f64(v, -1000.0, 1000.0)),
                            by: option(&toks, "by").and_then(|v| parse_clamped_f64(v, -3600.0, 3600.0)),
                            radius: option(&toks, "radius").and_then(|v| parse_clamped_f64(v, 0.0, 2000.0)),
                            dx: option(&toks, "dx").and_then(|v| parse_clamped_f64(v, -4000.0, 4000.0)),
                            dy: option(&toks, "dy").and_then(|v| parse_clamped_f64(v, -4000.0, 4000.0)),
                            ease,
                            stagger,
                            one_by_one,
                            trail,
                            trail_gap,
                        },
                    ));
                    has_content = true;
                }
                "react" => {
                    if reacts.len() >= MAX_REACTS {
                        ir.warn(n, format!("Maximum {MAX_REACTS} reacts per @kinetic scene; skipped."));
                        continue;
                    }
                    let Some(target) = toks.get(1) else {
                        ir.warn(n, "react syntax: react TARGET on:TRIGGER [do:..] [amount:..] [sound:..].");
                        continue;
                    };
                    let Some(on_raw) = option(&toks, "on") else {
                        ir.warn(n, format!("react \"{target}\" requires on:click|hover|key:<k>|beat|slider:<name>|audio:<band>."));
                        continue;
                    };
                    let (on, key, slider, band) = match on_raw.to_ascii_lowercase().as_str() {
                        "click" | "hover" | "beat" => (on_raw.to_ascii_lowercase(), None, None, None),
                        _ => {
                            if let Some(k) = on_raw.strip_prefix("key:").filter(|k| !k.is_empty()) {
                                ("key".to_string(), Some(k.chars().take(16).collect()), None, None)
                            } else if let Some(s) = on_raw.strip_prefix("slider:").filter(|s| !s.is_empty()) {
                                ("slider".to_string(), None, Some(s.to_string()), None)
                            } else if let Some(b) = on_raw.strip_prefix("audio:") {
                                let bl = b.to_ascii_lowercase();
                                if ALLOWED_BANDS.contains(&bl.as_str()) {
                                    ("audio".to_string(), None, None, Some(bl))
                                } else {
                                    ir.error(n, format!("Unknown audio band \"{b}\". Use low, mid, high, or pitch."));
                                    continue;
                                }
                            } else {
                                ir.error(n, format!("Unknown react trigger \"on:{on_raw}\"."));
                                continue;
                            }
                        }
                    };
                    let do_kind = option(&toks, "do").and_then(|d| {
                        let low = d.to_ascii_lowercase();
                        if ALLOWED_DO_KINDS.contains(&low.as_str()) {
                            Some(low)
                        } else {
                            ir.warn(n, format!("Unknown react action \"do:{d}\"."));
                            None
                        }
                    });
                    let sound = option(&toks, "sound").and_then(|s| {
                        if is_valid_sound(s) {
                            Some(s.to_ascii_lowercase())
                        } else {
                            ir.warn(n, format!("Unknown sound \"{s}\"."));
                            None
                        }
                    });
                    reacts.push(React {
                        target: target.clone(),
                        on,
                        key,
                        slider,
                        band,
                        do_kind,
                        amount: option(&toks, "amount").and_then(|v| parse_clamped_f64(v, -1000.0, 1000.0)),
                        sound,
                    });
                    has_content = true;
                }
                "mode" => {
                    if let Some(m) = toks.get(1) {
                        preset_mode = Some(m.to_ascii_lowercase());
                        has_content = true;
                    }
                }
                "count" => {
                    if let Some(c) = toks.get(1).and_then(|v| v.parse::<usize>().ok()) {
                        preset_count = c.clamp(4, MAX_PRIMITIVES);
                        has_content = true;
                    }
                }
                "spread" | "spacing" => {
                    if let Some(s) = toks.get(1).and_then(|v| parse_clamped_f64(v, 1.0, 60.0)) {
                        preset_spread = s;
                        has_content = true;
                    }
                }
                "pulse" => {
                    if let Some(p) = toks.get(1).and_then(|v| parse_clamped_f64(v, 0.0, 3.0)) {
                        preset_pulse = p;
                        has_content = true;
                    }
                }
                "angle" => {
                    if let Some(a) = toks.get(1).and_then(|v| parse_clamped_f64(v, -360.0, 360.0)) {
                        preset_angle = Some(a);
                    }
                    has_content = true;
                }
                "title" => {
                    has_content = true;
                }
                _ => {
                    ir.warn(n, format!("Skipped \"{raw_line}\"."));
                }
            }
        }

        if shapes.is_empty() && repeats.is_empty() && bars.is_empty() {
            if let Some(mode) = preset_mode.as_deref() {
                match mode {
                    "phyllotaxis" | "spiral" | "sunflower" => {
                        shapes.push(Shape {
                            id: "seed".into(),
                            kind: "circle".into(),
                            r: Some(4.2),
                            w: None,
                            h: None,
                            sides: None,
                            points: None,
                            inner: None,
                            thickness: None,
                            from_deg: None,
                            to_deg: None,
                            waves: None,
                            text: None,
                            x: None,
                            y: None,
                            fill: Some("#f59e0b".into()),
                            grad_from: None,
                            grad_to: None,
                            stroke: None,
                            sw: None,
                            glow: Some(5.0),
                            blend: None,
                            opacity: Some(0.95),
                        });
                        repeats.push((
                            1,
                            Repeat {
                                id: "head".into(),
                                source: "seed".into(),
                                count: preset_count,
                                layout: "spiral".into(),
                                radius: None,
                                spacing: Some(preset_spread),
                                gap: None,
                                cols: None,
                                facing_out: Some(false),
                                hue_from: Some(38.0),
                                hue_to: Some(285.0),
                                scale_step: Some(0.004),
                                angle_deg: preset_angle,
                            },
                        ));
                        motions.push((
                            1,
                            RawEvery::Seconds(3.2),
                            Motion {
                                target: "head".into(),
                                kind: "pulse".into(),
                                every: 3.2,
                                to: Some((1.0 + preset_pulse * 0.6).clamp(1.05, 1.8)),
                                by: None,
                                radius: None,
                                dx: None,
                                dy: None,
                                ease: "sine".into(),
                                stagger: Some(0.015),
                                one_by_one: Some(true),
                                trail: None,
                                trail_gap: None,
                            },
                        ));
                        motions.push((
                            1,
                            RawEvery::Seconds(28.0),
                            Motion {
                                target: "head".into(),
                                kind: "spin".into(),
                                every: 28.0,
                                to: None,
                                by: None,
                                radius: None,
                                dx: None,
                                dy: None,
                                ease: "linear".into(),
                                stagger: None,
                                one_by_one: Some(false),
                                trail: None,
                                trail_gap: None,
                            },
                        ));
                        if sliders.is_empty() {
                            sliders.push(Slider {
                                name: "spread".into(),
                                min: 3.0,
                                max: 11.0,
                                value: preset_spread.clamp(3.0, 11.0),
                                label: "Spread".into(),
                            });
                            reacts.push(React {
                                target: "head".into(),
                                on: "slider".into(),
                                key: None,
                                slider: Some("spread".into()),
                                band: None,
                                do_kind: Some("scale".into()),
                                amount: Some(1.35),
                                sound: None,
                            });
                        }
                    }
                    _ => {
                        shapes.push(Shape {
                            id: "orb".into(),
                            kind: "circle".into(),
                            r: Some(7.0),
                            w: None,
                            h: None,
                            sides: None,
                            points: None,
                            inner: None,
                            thickness: None,
                            from_deg: None,
                            to_deg: None,
                            waves: None,
                            text: None,
                            x: None,
                            y: None,
                            fill: Some("#38bdf8".into()),
                            grad_from: None,
                            grad_to: None,
                            stroke: None,
                            sw: None,
                            glow: Some(8.0),
                            blend: None,
                            opacity: Some(0.95),
                        });
                        repeats.push((
                            1,
                            Repeat {
                                id: "ring".into(),
                                source: "orb".into(),
                                count: preset_count.min(48),
                                layout: "ring".into(),
                                radius: Some(85.0),
                                spacing: None,
                                gap: None,
                                cols: None,
                                facing_out: Some(true),
                                hue_from: Some(190.0),
                                hue_to: Some(320.0),
                                scale_step: None,
                                angle_deg: None,
                            },
                        ));
                        motions.push((
                            1,
                            RawEvery::Seconds(6.0),
                            Motion {
                                target: "ring".into(),
                                kind: "spin".into(),
                                every: 6.0,
                                to: None,
                                by: None,
                                radius: None,
                                dx: None,
                                dy: None,
                                ease: "linear".into(),
                                stagger: None,
                                one_by_one: Some(false),
                                trail: None,
                                trail_gap: None,
                            },
                        ));
                    }
                }
            }
        }

        if !has_content {
            return;
        }

        // Resolve beat-based durations using the final scene bpm.
        let mut final_bars: Vec<(u32, Bars)> = bars
            .into_iter()
            .map(|(line, every, mut b)| {
                b.every = every.to_seconds(bpm);
                (line, b)
            })
            .collect();
        let mut final_motions: Vec<(u32, Motion)> = motions
            .into_iter()
            .map(|(line, every, mut m)| {
                m.every = every.to_seconds(bpm);
                (line, m)
            })
            .collect();

        // Enforce global primitive cap (max 1200 instanced primitives).
        let shape_ids: BTreeSet<&str> = shapes.iter().map(|s| s.id.as_str()).collect();
        let repeated_sources: BTreeSet<&str> = repeats.iter().map(|(_, r)| r.source.as_str()).collect();
        let standalone_count = shapes
            .iter()
            .filter(|s| !repeated_sources.contains(s.id.as_str()))
            .count();
        let mut prim_budget = MAX_PRIMITIVES.saturating_sub(standalone_count);

        let mut clamped_repeats = Vec::with_capacity(repeats.len());
        for (line, mut rep) in repeats {
            if !shape_ids.contains(rep.source.as_str()) {
                ir.warn(line, format!("repeat \"{}\" references unknown shape \"{}\".", rep.id, rep.source));
            }
            if rep.count > prim_budget {
                ir.warn(
                    line,
                    format!(
                        "repeat \"{}\" clamped from {} to {} to stay within {MAX_PRIMITIVES} primitives.",
                        rep.id, rep.count, prim_budget
                    ),
                );
                rep.count = prim_budget;
            }
            if rep.count > 0 {
                prim_budget -= rep.count;
                clamped_repeats.push(rep);
            }
        }

        let mut clamped_bars = Vec::with_capacity(final_bars.len());
        for (line, mut bar) in final_bars.drain(..) {
            if bar.values.len() > prim_budget {
                ir.warn(
                    line,
                    format!(
                        "bars \"{}\" truncated from {} to {} values to stay within {MAX_PRIMITIVES} primitives.",
                        bar.id,
                        bar.values.len(),
                        prim_budget
                    ),
                );
                bar.values.truncate(prim_budget);
                for step in &mut bar.steps {
                    step.truncate(prim_budget);
                }
            }
            if !bar.values.is_empty() {
                prim_budget -= bar.values.len();
                clamped_bars.push(bar);
            }
        }

        // Enforce global trail ghost cap (max 400).
        let mut trail_budget = MAX_TRAIL_GHOSTS;
        let clamped_motions: Vec<Motion> = final_motions
            .drain(..)
            .map(|(line, mut m)| {
                if let Some(t) = m.trail {
                    if t > trail_budget {
                        ir.warn(
                            line,
                            format!(
                                "motion \"{}\" trail clamped from {t} to {trail_budget} to stay within {MAX_TRAIL_GHOSTS} ghosts.",
                                m.target
                            ),
                        );
                        m.trail = (trail_budget > 0).then_some(trail_budget);
                    }
                    trail_budget = trail_budget.saturating_sub(m.trail.unwrap_or(0));
                }
                m
            })
            .collect();

        let doc = KineticDoc {
            version: 1,
            view,
            bg,
            bpm,
            grain,
            readout,
            sliders,
            shapes,
            repeats: clamped_repeats,
            bars: clamped_bars,
            motions: clamped_motions,
            reacts,
        };
        if let Ok(json) = serde_json::to_value(doc) {
            ir.push(Op::Embed {
                id: ir.id("kinetic"),
                tag: KitTag::DidactumKinetic,
                json,
            });
        }
    }
);
