//! Times the beats of a laid-out explainer and writes their moves.
use std::collections::BTreeMap;

use render::motion::auto::presets;
use render::motion::tracks::prop;
use render::motion::{reading_secs, schedule, Beat, Shape, Value, PROPERTIES};

use super::lower::{Builder, Parts, Wire};
use super::script::{Act, Diagnostic, NodeKind, Script};

const BUDGET_SECS: f64 = 29.5;

/// Times the beats and writes their moves.
pub(super) fn animate(
    builder: &mut Builder,
    script: &Script,
    parts: &mut [Parts],
    wires: &[Wire],
    title: Option<Vec<String>>,
    captions: &[Vec<String>],
    notes: &mut Vec<Diagnostic>,
) {
    // First the length of every beat, and what each must wait for.
    let mut beats: Vec<Beat> = Vec::new();
    if let Some(text) = &script.title {
        beats.push(Beat { motion: 0.5, hold: reading_secs(text) * 0.5, after: Vec::new() });
    }
    let lead = beats.len();
    // The beat that last put words on each thing, and how long they take to read.
    let mut read: BTreeMap<usize, (usize, f64)> = BTreeMap::new();
    let mut said: Option<(usize, f64)> = None;
    for acts in &script.beats {
        let at = beats.len();
        let mut beat = Beat { motion: 0.7, hold: 0.0, after: Vec::new() };
        let (mut to_read, mut pause) = (0.0f64, 0.0f64);
        let keep = |beat: &mut Beat, node: usize| {
            if let Some((shown, secs)) = read.get(&node) {
                if *shown < at {
                    beat.after.push((*shown, secs + 0.8));
                }
            }
        };
        let mut fresh = Vec::new();
        for (_, act) in acts {
            match act {
                Act::Show(i) => {
                    let secs = reading_secs(&script.nodes[*i].label);
                    to_read += secs;
                    fresh.push((*i, secs));
                }
                Act::Connect(i) => to_read += reading_secs(&script.links[*i].label).max(0.6),
                Act::Highlight(_) => beat.motion = beat.motion.max(1.0),
                Act::Relabel(i, text) => {
                    keep(&mut beat, *i);
                    beat.motion = beat.motion.max(0.8);
                    to_read += reading_secs(text);
                    fresh.push((*i, reading_secs(text)));
                }
                Act::Become(i, _) | Act::Hide(i) => keep(&mut beat, *i),
                Act::Narrate(text) => {
                    if let Some((before, secs)) = said {
                        beat.after.push((before, secs + 0.6));
                    }
                    said = Some((at, reading_secs(text)));
                    to_read = to_read.max(reading_secs(text));
                }
                Act::Pause(secs) => pause += secs,
            }
        }
        read.extend(fresh.into_iter().map(|(node, secs)| (node, (at, secs))));
        beat.hold = (to_read - beat.motion).max(0.4) + pause;
        beats.push(beat);
    }
    let timeline = schedule(&beats, BUDGET_SECS);
    if timeline.squeeze < 0.75 {
        let message = "Too long for one scene, so it is rushed. Split it into two.".to_string();
        notes.push(Diagnostic { line: 0, message });
    }
    builder.spec.secs = Some(timeline.secs);
    let q = timeline.squeeze;

    if let Some(ids) = &title {
        for id in ids {
            builder.fade(0, id, 0.0, 0.4, 0.0, 1.0);
        }
    }
    let mut gone = vec![false; parts.len()];
    let mut drawn = vec![false; wires.len()];
    let mut caption: Option<usize> = None;
    let mut next_caption = 0;
    let mut steps: Vec<(f64, String)> = Vec::new();
    for (acts, slot) in script.beats.iter().zip(timeline.slots.iter().skip(lead)) {
        let t = slot.start;
        let mut label = String::new();
        for (line, act) in acts {
            let line = *line;
            match act {
                Act::Show(i) => {
                    for (id, rest) in parts[*i].visible() {
                        builder.fade(line, &id, t, 0.5 * q, 0.0, rest);
                    }
                    if label.is_empty() {
                        label = script.nodes[*i].label.clone();
                    }
                }
                Act::Connect(i) => {
                    drawn[*i] = true;
                    let wire = &wires[*i];
                    for (k, id) in wire.parts.iter().enumerate() {
                        if k == 0 {
                            builder.mv(line, id, prop::DRAW, t, 0.6 * q, Value::Scalar(0.0), Value::Scalar(1.0), presets::SETTLE);
                        } else {
                            builder.fade(line, id, t + 0.45 * q, 0.3 * q, 0.0, 1.0);
                        }
                    }
                }
                Act::Highlight(i) if !gone[*i] => {
                    let solid = matches!(script.nodes[*i].kind, NodeKind::Solid(_));
                    for (id, _) in parts[*i].visible() {
                        let shape = builder.spec.elements.iter().find(|e| e.id == id).map(|e| e.shape.clone());
                        let after = t + 0.1 * q;
                        match shape {
                            Some(Shape::Rect { .. } | Shape::Circle) => {
                                let (thin, thick) = (Value::Scalar(1.5), Value::Scalar(5.0));
                                builder.pulse(line, &id, prop::WEIGHT, after, 0.9 * q, thin, thick);
                                builder.pulse(line, &id, prop::SCALE, after, 0.9 * q, Value::Scalar(1.0), Value::Scalar(1.08));
                            }
                            Some(Shape::Text { .. }) if !solid => {
                                builder.pulse(line, &id, prop::SCALE, after, 0.9 * q, Value::Scalar(1.0), Value::Scalar(1.1));
                            }
                            Some(_) => {
                                builder.pulse(line, &id, prop::WEIGHT, after, 0.9 * q, Value::Scalar(2.0), Value::Scalar(5.0));
                            }
                            None => {}
                        }
                    }
                }
                Act::Relabel(i, _) if !gone[*i] => {
                    let old = parts[*i].words.get(parts[*i].wording).cloned().unwrap_or_default();
                    parts[*i].wording += 1;
                    let new = parts[*i].words.get(parts[*i].wording).cloned().unwrap_or_default();
                    for id in &old {
                        builder.fade(line, id, t, 0.25 * q, 1.0, 0.0);
                    }
                    for id in &new {
                        builder.fade(line, id, t + 0.3 * q, 0.35 * q, 0.0, 1.0);
                    }
                }
                Act::Become(i, _) | Act::Hide(i) if !gone[*i] => {
                    gone[*i] = true;
                    for (id, rest) in parts[*i].visible() {
                        builder.fade(line, &id, t, 0.4 * q, rest, 0.0);
                    }
                    // Its arrows go with it.
                    for (w, wire) in wires.iter().enumerate() {
                        if drawn[w] && (script.links[w].from == *i || script.links[w].to == *i) {
                            drawn[w] = false;
                            for id in &wire.parts {
                                builder.fade(line, id, t, 0.4 * q, 1.0, 0.0);
                            }
                        }
                    }
                    if let Act::Become(_, to) = act {
                        for (id, _) in parts[*to].visible() {
                            // A stroke has no size to grow, so it thickens, as when highlighted.
                            let element = builder.spec.elements.iter().find(|e| e.id == id);
                            let (row, rest, peak) = match element {
                                Some(e) if matches!(e.shape, Shape::Line { .. } | Shape::Path(_)) => {
                                    let set = e.set.iter().find(|(row, _)| *row == prop::WEIGHT);
                                    let own = set.map_or(PROPERTIES[prop::WEIGHT].resting(), |(_, v)| *v);
                                    (prop::WEIGHT, own, Value::Scalar(5.0))
                                }
                                _ => (prop::SCALE, Value::Scalar(1.0), Value::Scalar(1.1)),
                            };
                            builder.pulse(line, &id, row, t + 0.3 * q, 0.6 * q, rest, peak);
                        }
                    }
                }
                Act::Narrate(text) => {
                    // The old caption is gone before the new one arrives.
                    if let Some(old) = caption {
                        for id in &captions[old] {
                            builder.fade(line, id, t, 0.2 * q, 1.0, 0.0);
                        }
                    }
                    for id in &captions[next_caption] {
                        builder.fade(line, id, t + 0.25 * q, 0.35 * q, 0.0, 1.0);
                    }
                    caption = Some(next_caption);
                    next_caption += 1;
                    label = text.clone();
                }
                _ => {}
            }
        }
        steps.push((t, label.chars().take(48).collect()));
    }
    let count = steps.len();
    let most = count.min(render::motion::scene::MAX_STEPS);
    builder.spec.steps = (0..most).map(|i| steps[i * count / most].clone()).collect();
}
