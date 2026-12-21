//! Declarative 2.5D cross-section stacker & safe calculus revolution evaluator.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use crate::script::{option, words};
use serde::Serialize;

const MAX_SLICES: usize = 64;
const MAX_SHAPES_PER_SLICE: usize = 32;
const MAX_POLY_POINTS: usize = 64;
const MAX_EXPR_TOKENS: usize = 128;
const MAX_EXPR_DEPTH: usize = 24;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RevolveSpec {
    expr: String,
    from: f64,
    to: f64,
    slices: usize,
    color: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StackDoc {
    version: u8,
    view: [f64; 2],
    bg: String,
    angle: f64,
    tilt: f64,
    step: f64,
    explode: f64,
    depth_shade: bool,
    spin: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    revolve: Option<RevolveSpec>,
    slices: Vec<Slice>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Slice {
    label: String,
    z: f64,
    color: String,
    opacity: f64,
    shapes: Vec<SliceShape>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SliceShape {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inner: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rx: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ry: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pts: Option<Vec<[f64; 2]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stroke: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

fn parse_clamped_f64(raw: &str, lo: f64, hi: f64) -> Option<f64> {
    let v = raw.trim().parse::<f64>().ok()?;
    v.is_finite().then(|| v.clamp(lo, hi))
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

fn parse_polygon_points(raw: &str) -> Option<Vec<[f64; 2]>> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        let parsed: Vec<[f64; 2]> = serde_json::from_str(trimmed).ok()?;
        let mut out = Vec::with_capacity(parsed.len().min(MAX_POLY_POINTS));
        for [x, y] in parsed.into_iter().take(MAX_POLY_POINTS) {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            out.push([x.clamp(-2000.0, 2000.0), y.clamp(-2000.0, 2000.0)]);
        }
        return (out.len() >= 3).then_some(out);
    }
    let mut out = Vec::new();
    for pair in trimmed.split(';').take(MAX_POLY_POINTS) {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let (xs, ys) = pair.split_once(',')?;
        let x = parse_clamped_f64(xs, -2000.0, 2000.0)?;
        let y = parse_clamped_f64(ys, -2000.0, 2000.0)?;
        out.push([x, y]);
    }
    (out.len() >= 3).then_some(out)
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    LParen,
    RParen,
}

fn tokenize_expr(input: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if out.len() >= MAX_EXPR_TOKENS {
            return Err("expression exceeds maximum token limit".into());
        }
        let ch = bytes[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if ch.is_ascii_digit() || ch == '.' {
            let start = i;
            let mut dots = 0usize;
            while i < bytes.len() && ((bytes[i] as char).is_ascii_digit() || bytes[i] == b'.') {
                if bytes[i] == b'.' {
                    dots += 1;
                    if dots > 1 {
                        return Err("invalid number literal".into());
                    }
                }
                i += 1;
            }
            let num: f64 = input[start..i]
                .parse()
                .map_err(|_| format!("invalid number \"{}\"", &input[start..i]))?;
            if !num.is_finite() {
                return Err("number must be finite".into());
            }
            out.push(Tok::Num(num));
            continue;
        }
        if ch.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i] as char).is_ascii_alphanumeric() {
                i += 1;
            }
            out.push(Tok::Ident(input[start..i].to_ascii_lowercase()));
            continue;
        }
        let tok = match ch {
            '+' => Tok::Plus,
            '-' => Tok::Minus,
            '*' => Tok::Star,
            '/' => Tok::Slash,
            '^' => Tok::Caret,
            '(' => Tok::LParen,
            ')' => Tok::RParen,
            _ => return Err(format!("unsupported character '{ch}' in expression")),
        };
        out.push(tok);
        i += 1;
    }
    if out.is_empty() {
        return Err("empty expression".into());
    }
    Ok(out)
}

struct ExprParser<'a> {
    toks: &'a [Tok],
    pos: usize,
    x: f64,
    depth: usize,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Tok> {
        let t = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err("expression nesting too deep".into());
        }
        Ok(())
    }

    fn parse_add(&mut self) -> Result<f64, String> {
        self.enter()?;
        let mut lhs = self.parse_mul()?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Plus => {
                    self.bump();
                    lhs += self.parse_mul()?;
                }
                Tok::Minus => {
                    self.bump();
                    lhs -= self.parse_mul()?;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                self.depth -= 1;
                return Err("expression overflowed to non-finite value".into());
            }
        }
        self.depth -= 1;
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<f64, String> {
        let mut lhs = self.parse_unary()?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Star => {
                    self.bump();
                    lhs *= self.parse_unary()?;
                }
                Tok::Slash => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    if rhs.abs() < 1e-12 {
                        return Err("division by zero".into());
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                return Err("expression overflowed to non-finite value".into());
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<f64, String> {
        self.enter()?;
        let res = match self.peek().cloned() {
            Some(Tok::Plus) => {
                self.bump();
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.bump();
                Ok(-self.parse_unary()?)
            }
            _ => self.parse_pow(),
        };
        self.depth -= 1;
        res
    }

    fn parse_pow(&mut self) -> Result<f64, String> {
        let base = self.parse_primary()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            self.bump();
            let exp = self.parse_unary()?;
            let val = base.powf(exp);
            if !val.is_finite() {
                return Err("power produced non-finite value".into());
            }
            return Ok(val);
        }
        Ok(base)
    }

    fn parse_primary(&mut self) -> Result<f64, String> {
        match self.bump().cloned() {
            Some(Tok::Num(v)) => Ok(v),
            Some(Tok::Ident(name)) => match name.as_str() {
                "x" => Ok(self.x),
                "pi" => Ok(std::f64::consts::PI),
                "e" => Ok(std::f64::consts::E),
                "sin" | "cos" | "sqrt" | "abs" => {
                    if !matches!(self.bump(), Some(Tok::LParen)) {
                        return Err(format!("expected '(' after \"{name}\""));
                    }
                    let arg = self.parse_add()?;
                    if !matches!(self.bump(), Some(Tok::RParen)) {
                        return Err(format!("expected ')' after \"{name}(...)\""));
                    }
                    let out = match name.as_str() {
                        "sin" => arg.sin(),
                        "cos" => arg.cos(),
                        "sqrt" => {
                            if arg < 0.0 {
                                return Err("sqrt of negative value".into());
                            }
                            arg.sqrt()
                        }
                        "abs" => arg.abs(),
                        _ => unreachable!(),
                    };
                    if !out.is_finite() {
                        return Err(format!("{name} produced non-finite value"));
                    }
                    Ok(out)
                }
                _ => Err(format!("unknown identifier \"{name}\"")),
            },
            Some(Tok::LParen) => {
                let inner = self.parse_add()?;
                if !matches!(self.bump(), Some(Tok::RParen)) {
                    return Err("unclosed '(' in expression".into());
                }
                Ok(inner)
            }
            Some(other) => Err(format!("unexpected token {other:?}")),
            None => Err("unexpected end of expression".into()),
        }
    }
}

/// Safe pure-Rust math evaluator supporting `x`, `pi`, `e`, `+ - * / ^`, `sin`, `cos`, `sqrt`, `abs`, and parens.
fn eval_expr(expr: &str, x: f64) -> Result<f64, String> {
    let toks = tokenize_expr(expr)?;
    let mut parser = ExprParser { toks: &toks, pos: 0, x, depth: 0 };
    let val = parser.parse_add()?;
    if parser.pos != toks.len() {
        return Err("unexpected trailing tokens in expression".into());
    }
    if val.is_finite() {
        Ok(val)
    } else {
        Err("expression produced non-finite value".into())
    }
}

crate::form!(
    Stack,
    FormCard {
        id: "stack",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Stack 2.5D cross-section slices for cutaway anatomy, strata, contours, or calculus volumes of revolution.",
        keywords: &[
            "stack",
            "slice",
            "slices",
            "cross-section",
            "cutaway",
            "strata",
            "layers",
            "revolve",
            "revolution",
            "volume",
            "contour",
            "anatomy",
            "2.5d",
        ],
        syntax_hint: "view W H · bg theme|#HEX · angle DEG · tilt 0..1 · step N · explode 0..1 · depth_shade on|off · spin DEG_S · slice LABEL [z:N color:#.. opacity:..] then circle|ring|rect|ellipse|polygon|dot · revolve expr:\"sqrt(x)\" from:0 to:4 slices:18 color:#38bdf8",
        example: "view 420 320\nbg #0b1118\nangle 35\ntilt 0.55\nstep 6\ndepth_shade on\nspin 12\nrevolve expr:\"sqrt(x)\" from:0 to:4 slices:18 color:#38bdf8",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut view = [420.0_f64, 320.0_f64];
        let mut bg = "#0b1118".to_string();
        let mut angle = 35.0_f64;
        let mut tilt = 0.55_f64;
        let mut step = 6.0_f64;
        let mut explode = 0.0_f64;
        let mut depth_shade = true;
        let mut spin = 0.0_f64;
        let mut revolve: Option<RevolveSpec> = None;
        let mut slices: Vec<Slice> = Vec::new();
        let mut active_range: Option<(usize, usize)> = None;
        let mut has_content = false;
        let mut pending_curve: Option<String> = None;
        let mut pending_domain: Option<(f64, f64)> = None;
        let mut pending_disks: usize = 16;
        let mut pending_color: String = "#38bdf8".to_string();

        for (n, raw_line) in block.lines() {
            let toks = words(raw_line);
            let Some(verb) = toks.first().map(|s| s.to_ascii_lowercase()) else {
                continue;
            };
            match verb.as_str() {
                "view" => {
                    let (Some(ws), Some(hs)) = (toks.get(1), toks.get(2)) else {
                        ir.warn(n, "view expects width and height, e.g. view 420 320.");
                        continue;
                    };
                    match (parse_clamped_f64(ws, 64.0, 2560.0), parse_clamped_f64(hs, 64.0, 2560.0)) {
                        (Some(w), Some(h)) => {
                            view = [w, h];
                            has_content = true;
                        }
                        _ => ir.error(n, "view dimensions must be finite numbers."),
                    }
                }
                "bg" => {
                    let Some(c) = toks.get(1) else {
                        ir.warn(n, "bg expects a color or theme, e.g. bg theme or bg #0b1118.");
                        continue;
                    };
                    if is_safe_color(c) {
                        bg = if c.eq_ignore_ascii_case("theme") {
                            "theme".to_string()
                        } else {
                            c.clone()
                        };
                        has_content = true;
                    } else {
                        ir.error(n, format!("Invalid bg color \"{c}\"."));
                    }
                }
                "angle" => {
                    match toks.get(1).and_then(|v| parse_clamped_f64(v, -360.0, 360.0)) {
                        Some(v) => {
                            angle = v;
                            has_content = true;
                        }
                        None => ir.error(n, "angle expects a finite number in degrees."),
                    }
                }
                "tilt" => {
                    match toks.get(1).and_then(|v| parse_clamped_f64(v, 0.05, 1.0)) {
                        Some(v) => {
                            tilt = v;
                            has_content = true;
                        }
                        None => ir.error(n, "tilt expects a finite number between 0.05 and 1.0."),
                    }
                }
                "step" => {
                    match toks.get(1).and_then(|v| parse_clamped_f64(v, 0.5, 64.0)) {
                        Some(v) => {
                            step = v;
                            has_content = true;
                        }
                        None => ir.error(n, "step expects a finite positive number."),
                    }
                }
                "explode" => {
                    match toks.get(1).and_then(|v| parse_clamped_f64(v, 0.0, 1.0)) {
                        Some(v) => {
                            explode = v;
                            has_content = true;
                        }
                        None => ir.error(n, "explode expects a finite number between 0 and 1."),
                    }
                }
                "depth_shade" => {
                    match toks.get(1).and_then(|v| parse_bool(v)) {
                        Some(v) => {
                            depth_shade = v;
                            has_content = true;
                        }
                        None => ir.warn(n, "depth_shade expects on or off."),
                    }
                }
                "spin" => {
                    match toks.get(1).and_then(|v| parse_clamped_f64(v, -180.0, 180.0)) {
                        Some(v) => {
                            spin = v;
                            has_content = true;
                        }
                        None => ir.error(n, "spin expects a finite number in degrees/sec."),
                    }
                }
                "slice" => {
                    if slices.len() >= MAX_SLICES {
                        ir.warn(n, format!("Maximum {MAX_SLICES} slices per @stack scene; skipped."));
                        active_range = None;
                        continue;
                    }
                    let label = toks.get(1).filter(|t| !t.contains(':')).cloned().unwrap_or_else(|| format!("z{}", slices.len()));
                    let base_z = option(&toks, "z")
                        .and_then(|v| parse_clamped_f64(v, -1000.0, 1000.0))
                        .unwrap_or(slices.len() as f64);
                    let color = option(&toks, "color")
                        .filter(|c| is_safe_color(c))
                        .unwrap_or("#38bdf8")
                        .to_string();
                    let opacity = option(&toks, "opacity")
                        .and_then(|v| parse_clamped_f64(v, 0.0, 1.0))
                        .unwrap_or(1.0);
                    let repeat = option(&toks, "repeat")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                        .max(1);
                    let remaining = MAX_SLICES.saturating_sub(slices.len());
                    let actual = if repeat > remaining {
                        ir.warn(
                            n,
                            format!("slice \"{label}\" repeat clamped from {repeat} to {remaining} (max {MAX_SLICES} slices)."),
                        );
                        remaining
                    } else {
                        repeat
                    };
                    let start = slices.len();
                    for i in 0..actual {
                        let sl_label = if actual == 1 {
                            label.clone()
                        } else {
                            format!("{label}#{}", i + 1)
                        };
                        slices.push(Slice {
                            label: sl_label,
                            z: base_z + i as f64,
                            color: color.clone(),
                            opacity,
                            shapes: Vec::new(),
                        });
                    }
                    active_range = Some((start, slices.len()));
                    has_content = true;
                }
                "circle" | "ring" | "rect" | "ellipse" | "polygon" | "dot" => {
                    let Some((start, end)) = active_range else {
                        ir.warn(n, format!("Shape \"{verb}\" needs a preceding `slice LABEL` line."));
                        continue;
                    };
                    let color = option(&toks, "color").and_then(|c| {
                        if is_safe_color(c) {
                            Some(c.to_string())
                        } else {
                            ir.warn(n, format!("Invalid shape color \"{c}\"."));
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
                    let label = option(&toks, "label").map(|s| s.chars().take(80).collect());
                    let shape = match verb.as_str() {
                        "circle" => SliceShape {
                            kind: verb,
                            x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            r: option(&toks, "r").and_then(|v| parse_clamped_f64(v, 0.1, 2000.0)).or(Some(40.0)),
                            inner: None,
                            w: None,
                            h: None,
                            rx: None,
                            ry: None,
                            pts: None,
                            color,
                            stroke,
                            label,
                        },
                        "ring" => {
                            let r = option(&toks, "r").and_then(|v| parse_clamped_f64(v, 0.2, 2000.0)).unwrap_or(50.0);
                            let inner = option(&toks, "inner")
                                .and_then(|v| parse_clamped_f64(v, 0.0, r))
                                .unwrap_or(r * 0.6);
                            SliceShape {
                                kind: verb,
                                x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                                y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                                r: Some(r),
                                inner: Some(inner),
                                w: None,
                                h: None,
                                rx: None,
                                ry: None,
                                pts: None,
                                color,
                                stroke,
                                label,
                            }
                        }
                        "rect" => SliceShape {
                            kind: verb,
                            x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            r: None,
                            inner: None,
                            w: option(&toks, "w").and_then(|v| parse_clamped_f64(v, 0.1, 4000.0)).or(Some(80.0)),
                            h: option(&toks, "h").and_then(|v| parse_clamped_f64(v, 0.1, 4000.0)).or(Some(50.0)),
                            rx: None,
                            ry: None,
                            pts: None,
                            color,
                            stroke,
                            label,
                        },
                        "ellipse" => SliceShape {
                            kind: verb,
                            x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)),
                            r: None,
                            inner: None,
                            w: None,
                            h: None,
                            rx: option(&toks, "rx").and_then(|v| parse_clamped_f64(v, 0.1, 2000.0)).or(Some(60.0)),
                            ry: option(&toks, "ry").and_then(|v| parse_clamped_f64(v, 0.1, 2000.0)).or(Some(36.0)),
                            pts: None,
                            color,
                            stroke,
                            label,
                        },
                        "polygon" => {
                            let Some(pts_raw) = option(&toks, "pts") else {
                                ir.error(n, "polygon requires pts:x1,y1;x2,y2;x3,y3.");
                                continue;
                            };
                            let Some(pts) = parse_polygon_points(pts_raw) else {
                                ir.error(n, format!("Invalid polygon points \"{pts_raw}\"."));
                                continue;
                            };
                            SliceShape {
                                kind: verb,
                                x: None,
                                y: None,
                                r: None,
                                inner: None,
                                w: None,
                                h: None,
                                rx: None,
                                ry: None,
                                pts: Some(pts),
                                color,
                                stroke,
                                label,
                            }
                        }
                        "dot" => SliceShape {
                            kind: verb,
                            x: option(&toks, "x").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)).or(Some(0.0)),
                            y: option(&toks, "y").and_then(|v| parse_clamped_f64(v, -2000.0, 2000.0)).or(Some(0.0)),
                            r: option(&toks, "r").and_then(|v| parse_clamped_f64(v, 0.5, 200.0)).or(Some(4.0)),
                            inner: None,
                            w: None,
                            h: None,
                            rx: None,
                            ry: None,
                            pts: None,
                            color,
                            stroke,
                            label,
                        },
                        _ => unreachable!(),
                    };
                    let mut warned_full = false;
                    for sl in &mut slices[start..end] {
                        if sl.shapes.len() >= MAX_SHAPES_PER_SLICE {
                            if !warned_full {
                                ir.warn(
                                    n,
                                    format!("Maximum {MAX_SHAPES_PER_SLICE} shapes per slice; skipped extra shape."),
                                );
                                warned_full = true;
                            }
                            continue;
                        }
                        sl.shapes.push(shape.clone());
                    }
                    has_content = true;
                }
                "revolve" => {
                    let Some(expr) = option(&toks, "expr") else {
                        ir.error(n, "revolve requires expr:\"...\", e.g. revolve expr:\"sqrt(x)\" from:0 to:4 slices:18.");
                        continue;
                    };
                    let (Some(from), Some(to)) = (
                        option(&toks, "from").and_then(|v| parse_clamped_f64(v, -1000.0, 1000.0)),
                        option(&toks, "to").and_then(|v| parse_clamped_f64(v, -1000.0, 1000.0)),
                    ) else {
                        ir.error(n, "revolve requires finite from:A and to:B bounds.");
                        continue;
                    };
                    if (to - from).abs() < 1e-6 {
                        ir.error(n, "revolve requires distinct from and to bounds.");
                        continue;
                    }
                    let requested = option(&toks, "slices")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(16)
                        .max(1);
                    let remaining = MAX_SLICES.saturating_sub(slices.len());
                    if remaining == 0 {
                        ir.warn(n, format!("Maximum {MAX_SLICES} slices reached; revolve skipped."));
                        continue;
                    }
                    let count = if requested > remaining {
                        ir.warn(
                            n,
                            format!("revolve slices clamped from {requested} to {remaining} (max {MAX_SLICES})."),
                        );
                        remaining
                    } else {
                        requested
                    };
                    let color = option(&toks, "color")
                        .filter(|c| is_safe_color(c))
                        .unwrap_or("#38bdf8")
                        .to_string();
                    let opacity = option(&toks, "opacity")
                        .and_then(|v| parse_clamped_f64(v, 0.0, 1.0))
                        .unwrap_or(0.92);
                    let explicit_scale = option(&toks, "scale").and_then(|v| parse_clamped_f64(v, 0.1, 500.0));

                    let mut samples: Vec<(f64, f64)> = Vec::with_capacity(count);
                    let mut first_err: Option<String> = None;
                    for i in 0..count {
                        let t = (i as f64 + 0.5) / count as f64;
                        let x = from + t * (to - from);
                        match eval_expr(expr, x) {
                            Ok(y) => samples.push((x, y.abs())),
                            Err(err) => {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                            }
                        }
                    }
                    if samples.is_empty() {
                        let why = first_err.unwrap_or_else(|| "no valid samples".into());
                        ir.error(n, format!("revolve failed for \"{expr}\": {why}."));
                        continue;
                    }
                    if let Some(err) = first_err {
                        ir.warn(n, format!("revolve skipped invalid sample(s) for \"{expr}\": {err}."));
                    }
                    let max_r = samples.iter().map(|(_, r)| *r).fold(0.0_f64, f64::max);
                    let auto_scale = if max_r > 1e-6 {
                        (view[0].min(view[1]) * 0.34) / max_r
                    } else {
                        1.0
                    };
                    let scale = explicit_scale.unwrap_or(auto_scale);
                    let base_z = slices.len() as f64;
                    for (i, (x, raw_r)) in samples.into_iter().enumerate() {
                        let r = (raw_r * scale).clamp(0.5, 1000.0);
                        slices.push(Slice {
                            label: format!("x={x:.2}"),
                            z: base_z + i as f64,
                            color: color.clone(),
                            opacity,
                            shapes: vec![SliceShape {
                                kind: "circle".to_string(),
                                x: Some(0.0),
                                y: Some(0.0),
                                r: Some(r),
                                inner: None,
                                w: None,
                                h: None,
                                rx: None,
                                ry: None,
                                pts: None,
                                color: Some(color.clone()),
                                stroke: None,
                                label: None,
                            }],
                        });
                    }
                    revolve = Some(RevolveSpec {
                        expr: expr.to_string(),
                        from,
                        to,
                        slices: count,
                        color,
                    });
                    active_range = None;
                    has_content = true;
                }
                "yaw" => {
                    if let Some(v) = toks.get(1).and_then(|v| parse_clamped_f64(v, -360.0, 360.0)) {
                        angle = v;
                        has_content = true;
                    }
                }
                "pitch" => {
                    if let Some(v) = toks.get(1).and_then(|v| parse_clamped_f64(v, 5.0, 85.0)) {
                        tilt = (v.to_radians().sin()).clamp(0.15, 0.95);
                        has_content = true;
                    }
                }
                "curve" | "expr" => {
                    if let Some(expr) = toks.get(1) {
                        pending_curve = Some(expr.clone());
                        has_content = true;
                    }
                }
                "domain" => {
                    if let Some((a, b)) = toks.get(1).and_then(|s| s.split_once("..")) {
                        if let (Some(lo), Some(hi)) = (
                            parse_clamped_f64(a, -1000.0, 1000.0),
                            parse_clamped_f64(b, -1000.0, 1000.0),
                        ) {
                            pending_domain = Some((lo, hi));
                            has_content = true;
                        }
                    }
                }
                "disks" | "slices" => {
                    if let Some(c) = toks.get(1).and_then(|v| v.parse::<usize>().ok()) {
                        pending_disks = c.clamp(2, MAX_SLICES);
                        has_content = true;
                    }
                }
                "color" => {
                    if let Some(c) = toks.get(1).filter(|c| is_safe_color(c)) {
                        pending_color = c.clone();
                        has_content = true;
                    }
                }
                "mode" | "title" | "axis" => {
                    has_content = true;
                }
                _ => {
                    ir.warn(n, format!("Skipped \"{raw_line}\"."));
                }
            }
        }

        // Synthesize slices if the author used shorthand `curve`/`domain`/`disks` lines.
        if slices.is_empty() {
            if let Some(expr) = pending_curve.as_deref() {
                let (from, to) = pending_domain.unwrap_or((0.0, 4.0));
                if (to - from).abs() >= 1e-6 {
                    let count = pending_disks.clamp(2, MAX_SLICES);
                    let mut samples = Vec::with_capacity(count);
                    let mut curve_err: Option<String> = None;
                    for i in 0..count {
                        let t = (i as f64 + 0.5) / count as f64;
                        let x = from + t * (to - from);
                        match eval_expr(expr, x) {
                            Ok(y) => samples.push((x, y.abs())),
                            Err(msg) => {
                                curve_err = Some(msg);
                                break;
                            }
                        }
                    }
                    if let Some(msg) = curve_err {
                        ir.error(0, format!("curve \"{expr}\" failed: {msg}"));
                    }
                    let max_r = samples.iter().map(|(_, r)| *r).fold(0.0_f64, f64::max);
                    let scale = if max_r > 1e-6 { (view[0].min(view[1]) * 0.34) / max_r } else { 1.0 };
                    let emitted = samples.len();
                    for (i, (x, raw_r)) in samples.into_iter().enumerate() {
                        let r = (raw_r * scale).clamp(1.0, 1000.0);
                        slices.push(Slice {
                            label: format!("x={x:.2}"),
                            z: i as f64,
                            color: pending_color.clone(),
                            opacity: 0.92,
                            shapes: vec![SliceShape {
                                kind: "circle".to_string(),
                                x: Some(0.0),
                                y: Some(0.0),
                                r: Some(r),
                                inner: None,
                                w: None,
                                h: None,
                                rx: None,
                                ry: None,
                                pts: None,
                                color: Some(pending_color.clone()),
                                stroke: None,
                                label: None,
                            }],
                        });
                    }
                    if emitted > 0 {
                        revolve = Some(RevolveSpec {
                            expr: expr.to_string(),
                            from,
                            to,
                            slices: emitted,
                            color: pending_color.clone(),
                        });
                    }
                }
            }
        }

        if !has_content {
            return;
        }
        let doc = StackDoc {
            version: 1,
            view,
            bg,
            angle,
            tilt,
            step,
            explode,
            depth_shade,
            spin,
            revolve,
            slices,
        };
        if let Ok(json) = serde_json::to_value(doc) {
            ir.push(Op::Embed {
                id: ir.id("stack"),
                tag: KitTag::DidactumStack,
                json,
            });
        }
    }
);
