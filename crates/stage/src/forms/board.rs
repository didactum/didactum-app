//! The whiteboard: the form bare lines belong to.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Feel, Ir, Op, Place, Rel};
use crate::script::{
    extract_anchors, is_raw_vibration_spec, option, split_cue_anchor, words, RAW_VIBRATION_ERROR,
};

fn parse_rel_kind(rel: &str) -> Option<Rel> {
    Some(match rel {
        "right-of" => Rel::RightOf,
        "left-of" => Rel::LeftOf,
        "above" => Rel::Above,
        "below" => Rel::Below,
        "below-right-of" => Rel::BelowRightOf,
        "below-left-of" => Rel::BelowLeftOf,
        "above-right-of" => Rel::AboveRightOf,
        "above-left-of" => Rel::AboveLeftOf,
        "inside" => Rel::Inside,
        _ => return None,
    })
}

fn parse_rel(rel: &str, of: &str, self_id: &str, ir: &Ir) -> Option<Place> {
    let kind = parse_rel_kind(rel)?;
    let target = ir.id(of);
    // Ignore self-referential placement (e.g. `write line3 "..." below line3`).
    if of == self_id || target == ir.id(self_id) {
        return Some(Place::Auto);
    }
    Some(Place::Rel { rel: kind, of: target })
}

/// Extract placement from either spaced (`below pivot`) or colon (`below:pivot`) syntax,
/// skipping unrelated `key:value` modifiers like `as:anchor` or `feel:heavy`.
fn extract_place(tokens: &[&str], self_id: &str, ir: &Ir) -> Place {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if let Some((rel, of)) = tok.split_once(':') {
            if !of.is_empty() && parse_rel_kind(rel).is_some() {
                return parse_rel(rel, of, self_id, ir).unwrap_or(Place::Auto);
            }
        } else if parse_rel_kind(tok).is_some() {
            if let Some(of) = tokens.get(i + 1) {
                return parse_rel(tok, of, self_id, ir).unwrap_or(Place::Auto);
            }
        }
        i += 1;
    }
    Place::Auto
}

fn is_modifier_token(tok: &str) -> bool {
    if let Some((k, v)) = tok.split_once(':') {
        !v.is_empty()
            && (matches!(k, "as" | "feel" | "min" | "max" | "value" | "x" | "start" | "from" | "to" | "on")
                || parse_rel_kind(k).is_some())
    } else {
        parse_rel_kind(tok).is_some()
    }
}

fn normalize_mark(mark: &str) -> &str {
    match mark {
        "spot" => "spotlight",
        other => other,
    }
}

fn parse_feel_opt(n: u32, tokens: &[String], ir: &mut Ir) -> Option<Option<Feel>> {
    let Some(raw) = option(tokens, "feel") else {
        return Some(None);
    };
    match Feel::parse(raw) {
        Some(feel) => Some(Some(feel)),
        None => {
            ir.error(
                n,
                format!("Unknown feel \"{raw}\". Use feel:heavy, feel:sticky, feel:snap, or feel:detent."),
            );
            None
        }
    }
}

fn is_interactive_kind(kind: &str) -> bool {
    matches!(kind, "handle" | "slider" | "toggle" | "vector")
}

fn has_handle_bounds(tokens: &[String]) -> bool {
    option(tokens, "min").is_some()
        || option(tokens, "max").is_some()
        || option(tokens, "start").is_some()
        || option(tokens, "value").is_some()
}

crate::form!(
    Board,
    FormCard {
        id: "board",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Scene,
        when_to_use: "Sketch any idea as labelled things, arrows, handles, predictions, lies and word-anchored cues.",
        keywords: &["draw", "sketch", "diagram", "whiteboard", "show me"],
        syntax_hint: "put ID \"Label\" [rel OF] [as:handle feel:heavy|sticky|snap|detent] · link A -> B \"lbl\" · write ID \"text\" · mark ID NAME|lie why:\"…\"|reveal · set ID feel:… · sound rise|fall · say \"… [w]{a}\" · drop ID · trailing @a",
        example: "put sun \"Sun\"\nput earth \"Earth\" right-of sun\nlink sun -> earth \"sunlight\"\nsay \"The tilt makes [summer]{s}.\"\nmark earth spotlight @s",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        for (n, raw_line) in block.lines() {
            let (line, at) = split_cue_anchor(raw_line);
            let toks = words(line);
            let w: Vec<&str> = toks.iter().map(String::as_str).collect();

            if is_raw_vibration_spec(&toks) {
                ir.error(n, RAW_VIBRATION_ERROR);
                continue;
            }

            match w.as_slice() {
                ["put", id, third, rest @ ..] if is_modifier_token(third) => {
                    // Optional quoted label omitted before modifiers (e.g. `put d1 as:token below:pivot`).
                    let rest_toks = &toks[2..];
                    let rest_w = &w[2..];
                    let Some(feel) = parse_feel_opt(n, rest_toks, ir) else {
                        continue;
                    };
                    if let Some(kind) = option(rest_toks, "as") {
                        if is_interactive_kind(kind) || (kind == "token" && has_handle_bounds(rest_toks)) {
                            let min = option(rest_toks, "min").and_then(|v| v.parse().ok()).unwrap_or(0.0);
                            let max = option(rest_toks, "max").and_then(|v| v.parse().ok()).unwrap_or(1.0);
                            let value = option(rest_toks, "value")
                                .or_else(|| option(rest_toks, "start"))
                                .or_else(|| option(rest_toks, "x"))
                                .and_then(|v| v.parse().ok())
                                .unwrap_or((min + max) * 0.5);
                            ir.push(
                                Op::Handle {
                                    id: ir.id(id),
                                    param: (*id).to_string(),
                                    min,
                                    max,
                                    value,
                                    label: String::new(),
                                    feel,
                                    at: None,
                                }
                                .with_anchor(at),
                            );
                            continue;
                        }
                    }
                    let _ = rest;
                    let place = extract_place(rest_w, id, ir);
                    ir.push(
                        Op::Put {
                            id: ir.id(id),
                            label: String::new(),
                            glyph: String::new(),
                            place,
                            feel,
                            at: None,
                        }
                        .with_anchor(at),
                    );
                }
                ["put", id, label, rest @ ..] => {
                    let rest_toks = &toks[3..];
                    let Some(feel) = parse_feel_opt(n, rest_toks, ir) else {
                        continue;
                    };
                    if let Some(kind) = option(rest_toks, "as") {
                        if is_interactive_kind(kind) || (kind == "token" && has_handle_bounds(rest_toks)) {
                            let min = option(rest_toks, "min").and_then(|v| v.parse().ok()).unwrap_or(0.0);
                            let max = option(rest_toks, "max").and_then(|v| v.parse().ok()).unwrap_or(1.0);
                            let value = option(rest_toks, "value")
                                .or_else(|| option(rest_toks, "start"))
                                .or_else(|| option(rest_toks, "x"))
                                .and_then(|v| v.parse().ok())
                                .unwrap_or((min + max) * 0.5);
                            ir.push(
                                Op::Handle {
                                    id: ir.id(id),
                                    param: (*id).to_string(),
                                    min,
                                    max,
                                    value,
                                    label: (*label).to_string(),
                                    feel,
                                    at: None,
                                }
                                .with_anchor(at),
                            );
                            continue;
                        }
                    }
                    let place = extract_place(rest, id, ir);
                    ir.push(
                        Op::Put {
                            id: ir.id(id),
                            label: (*label).to_string(),
                            glyph: String::new(),
                            place,
                            feel,
                            at: None,
                        }
                        .with_anchor(at),
                    );
                }
                ["put", id] => ir.push(
                    Op::Put {
                        id: ir.id(id),
                        label: (*id).to_string(),
                        glyph: String::new(),
                        place: Place::Auto,
                        feel: None,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["link", from, "->", to, rest @ ..] => ir.push(
                    Op::Link {
                        id: ir.id(&format!("{from}>{to}")),
                        from: ir.id(from),
                        to: ir.id(to),
                        label: rest.first().copied().unwrap_or("").to_string(),
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["write", id, text, rest @ ..] => {
                    let place = extract_place(rest, id, ir);
                    ir.push(
                        Op::Text { id: ir.id(id), text: (*text).to_string(), place, at: None }
                            .with_anchor(at),
                    );
                }
                ["mark", id, "lie", ..] => {
                    let why = option(&toks[3..], "why").map(str::trim).filter(|s| !s.is_empty());
                    if why.is_none() {
                        ir.warn(
                            n,
                            "mark lie should include why:\"...\" so the saved lesson keeps the resolution.",
                        );
                    }
                    ir.push(
                        Op::Mark {
                            target: ir.id(id),
                            mark: "lie".into(),
                            why: why.map(str::to_string),
                            hidden: true,
                            at: None,
                        }
                        .with_anchor(at),
                    );
                }
                ["mark", id, "reveal"] => ir.push(
                    Op::Mark {
                        target: ir.id(id),
                        mark: "reveal".into(),
                        why: None,
                        hidden: false,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["mark", id, mark, ..] => ir.push(
                    Op::Mark {
                        target: ir.id(id),
                        mark: normalize_mark(mark).to_string(),
                        why: None,
                        hidden: false,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["mark", id] if at.is_some() => ir.push(
                    Op::Mark {
                        target: ir.id(id),
                        mark: "spotlight".into(),
                        why: None,
                        hidden: false,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["set", id, ..] => {
                    let opts = &toks[2..];
                    let Some(feel) = parse_feel_opt(n, opts, ir) else {
                        continue;
                    };
                    let full_id = ir.id(id);
                    let prior = ir
                        .ops
                        .iter()
                        .rev()
                        .find(|op| op.key() == Some(full_id.as_str()))
                        .cloned();
                    let min_opt = option(opts, "min").and_then(|v| v.parse::<f64>().ok());
                    let max_opt = option(opts, "max").and_then(|v| v.parse::<f64>().ok());
                    let val_opt = option(opts, "value")
                        .or_else(|| option(opts, "start"))
                        .or_else(|| option(opts, "x"))
                        .and_then(|v| v.parse::<f64>().ok());
                    let label_opt = option(opts, "label").map(str::to_string);
                    let place_opt = match extract_place(&w[2..], id, ir) {
                        Place::Auto => None,
                        other => Some(other),
                    };
                    match prior {
                        Some(Op::Handle {
                            id: pid,
                            param,
                            min,
                            max,
                            value,
                            label,
                            feel: pfeel,
                            ..
                        }) => {
                            let next_min = min_opt.unwrap_or(min);
                            let next_max = max_opt.unwrap_or(max);
                            let next_val = val_opt.unwrap_or(value).clamp(next_min, next_max);
                            ir.push(
                                Op::Handle {
                                    id: pid,
                                    param,
                                    min: next_min,
                                    max: next_max,
                                    value: next_val,
                                    label: label_opt.unwrap_or(label),
                                    feel: feel.or(pfeel),
                                    at: None,
                                }
                                .with_anchor(at),
                            );
                        }
                        Some(Op::Put {
                            id: pid,
                            label,
                            glyph,
                            place,
                            feel: pfeel,
                            ..
                        }) => {
                            if min_opt.is_some() || max_opt.is_some() || val_opt.is_some() {
                                let next_min = min_opt.unwrap_or(0.0);
                                let next_max = max_opt.unwrap_or(1.0);
                                let next_val = val_opt
                                    .unwrap_or((next_min + next_max) * 0.5)
                                    .clamp(next_min, next_max);
                                ir.push(
                                    Op::Handle {
                                        id: pid,
                                        param: (*id).to_string(),
                                        min: next_min,
                                        max: next_max,
                                        value: next_val,
                                        label: label_opt.unwrap_or(label),
                                        feel: feel.or(pfeel),
                                        at: None,
                                    }
                                    .with_anchor(at),
                                );
                            } else {
                                ir.push(
                                    Op::Put {
                                        id: pid,
                                        label: label_opt.unwrap_or(label),
                                        glyph,
                                        place: place_opt.unwrap_or(place),
                                        feel: feel.or(pfeel),
                                        at: None,
                                    }
                                    .with_anchor(at),
                                );
                            }
                        }
                        Some(Op::Text { id: pid, text, place, .. }) => {
                            ir.push(
                                Op::Text {
                                    id: pid,
                                    text: label_opt.unwrap_or(text),
                                    place: place_opt.unwrap_or(place),
                                    at: None,
                                }
                                .with_anchor(at),
                            );
                        }
                        _ => {
                            let min = min_opt.unwrap_or(0.0);
                            let max = max_opt.unwrap_or(1.0);
                            let value = val_opt.unwrap_or(0.0).clamp(min, max);
                            ir.push(
                                Op::Handle {
                                    id: full_id,
                                    param: (*id).to_string(),
                                    min,
                                    max,
                                    value,
                                    label: label_opt.unwrap_or_default(),
                                    feel,
                                    at: None,
                                }
                                .with_anchor(at),
                            );
                        }
                    }
                }
                ["sound", kind @ ("rise" | "fall")] => {
                    let hz = if *kind == "rise" { 660.0 } else { 220.0 };
                    ir.push(
                        Op::Note {
                            id: ir.id(&format!("sfx{n}")),
                            at_ms: 0,
                            dur_ms: 350,
                            hz,
                            voice: (*kind).to_string(),
                            at: None,
                        }
                        .with_anchor(at),
                    );
                }
                ["say", text] => {
                    let (clean, anchors) = extract_anchors(text);
                    ir.push(Op::Say { text: clean, anchors });
                }
                ["drop", id] => ir.push(Op::Drop { id: ir.id(id) }),
                _ => ir.warn(
                    n,
                    format!(
                        "Skipped \"{raw_line}\". Board lines start with put, link, write, mark, set, sound, say or drop."
                    ),
                ),
            }
        }
    }
);
