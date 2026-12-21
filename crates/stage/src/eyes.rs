//! Teacher eyes that need no pixels: a text account and ASCII occupancy map of the stage.
//! Generic over the IR, so a new form is covered without touching this file.
//! Hidden misconception-hunt rationales (`why`) are NEVER leaked into pre-reveal output.
use crate::ir::{Finding, Op};
use crate::layout::{LayoutState, STAGE_SIZE};
use std::collections::BTreeSet;

const GRID_W: usize = 40;
const GRID_H: usize = 16;

fn revealed_targets(scene: &[(String, Op)]) -> BTreeSet<&str> {
    scene
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark { target, mark, hidden: false, .. } if mark == "reveal" => {
                Some(target.as_str())
            }
            _ => None,
        })
        .collect()
}

pub fn text_map(scene: &[(String, Op)]) -> String {
    text_map_with_reveal(scene, false)
}

/// Render a leak-free text outline. Set `force_reveal` only for post-reveal resolution inspection.
pub fn text_map_with_reveal(scene: &[(String, Op)], force_reveal: bool) -> String {
    let revealed = revealed_targets(scene);
    let mut out = String::new();
    for (frame, op) in scene {
        let line = match op {
            Op::Scene { title } => format!("scene {title:?}"),
            Op::Frame { form, .. } => format!("[{frame}] {form}"),
            Op::Put { id, label, feel, at, .. } => {
                let mut s = format!("  {id} {label:?}");
                if let Some(f) = feel {
                    s.push_str(&format!(" feel:{}", format!("{f:?}").to_lowercase()));
                }
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Link { from, to, label, at, .. } => {
                let mut s = format!("  {from} -> {to} {label:?}");
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Text { id, text, at, .. } => {
                let mut s = format!("  {id} text {text:?}");
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Svg { id, label, width, height, at, .. } => {
                let mut s = format!("  {id} svg {label:?} ({width:.0}x{height:.0})");
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Mark { target, mark, why, hidden, at } => {
                if *hidden && !force_reveal && !revealed.contains(target.as_str()) {
                    // Never leak `why` or expose which element holds the hidden lie before reveal.
                    continue;
                }
                let mut s = format!("  mark {target} {mark}");
                if let Some(w) = why {
                    s.push_str(&format!(" why:{w:?}"));
                }
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Handle { id, param, value, feel, at, .. } => {
                let mut s = format!("  {id} handle {param}={value}");
                if let Some(f) = feel {
                    s.push_str(&format!(" feel:{}", format!("{f:?}").to_lowercase()));
                }
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Note { at_ms, dur_ms, hz, voice, at, .. } => {
                let mut s = format!("  {at_ms}ms {voice} {hz:.0}Hz for {dur_ms}ms");
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Field { id, expr, .. } => format!("  {id} field {expr}"),
            Op::Pulse { at_ms, kind, feel, at } => {
                let mut s = format!("  {at_ms}ms {:?}", kind).to_lowercase();
                if let Some(f) = feel {
                    s.push_str(&format!(" feel:{}", format!("{f:?}").to_lowercase()));
                }
                if let Some(a) = at {
                    s.push_str(&format!(" @{a}"));
                }
                s
            }
            Op::Embed { id, tag, .. } => format!("  {id} {tag:?}"),
            Op::Say { text, anchors } => {
                if anchors.is_empty() {
                    format!("  say {text:?}")
                } else {
                    let keys: Vec<_> = anchors.keys().map(String::as_str).collect();
                    format!("  say {text:?} [anchors: {}]", keys.join(", "))
                }
            }
            Op::Beat { n } => format!("-- beat {n} --"),
            Op::Gate { n, wait } => format!("-- gate {n} wait:{wait} --"),
            _ => continue,
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Compact ASCII occupancy grid showing where pinned rects land inside `0..=1000`.
pub fn occupancy_map(layout: &LayoutState) -> String {
    if layout.is_empty() {
        return String::new();
    }
    let mut grid = [['.'; GRID_W]; GRID_H];
    let mut legend = Vec::new();
    for (idx, rect) in layout.rects().enumerate() {
        let marker = char::from_digit((idx % 36) as u32, 36)
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or('#');
        legend.push(format!("{marker}={}", rect.id));
        let (x0, y0, x1, y1) = rect.bounds();
        let c0 = ((x0 / STAGE_SIZE) * GRID_W as f32).floor().clamp(0.0, (GRID_W - 1) as f32) as usize;
        let c1 = ((x1 / STAGE_SIZE) * GRID_W as f32).ceil().clamp(0.0, GRID_W as f32) as usize;
        let r0 = ((y0 / STAGE_SIZE) * GRID_H as f32).floor().clamp(0.0, (GRID_H - 1) as f32) as usize;
        let r1 = ((y1 / STAGE_SIZE) * GRID_H as f32).ceil().clamp(0.0, GRID_H as f32) as usize;
        for row in grid.iter_mut().take(r1.max(r0 + 1).min(GRID_H)).skip(r0) {
            for cell in row.iter_mut().take(c1.max(c0 + 1).min(GRID_W)).skip(c0) {
                *cell = if *cell == '.' || *cell == marker { marker } else { '!' };
            }
        }
    }
    let mut out = String::from("map (! = overlap):\n");
    for row in grid {
        out.extend(row);
        out.push('\n');
    }
    out.push_str(&legend.join(" "));
    out.push('\n');
    out
}

/// Compact audit report combining findings and the ASCII occupancy map.
pub fn audit_report(findings: &[Finding], layout: &LayoutState) -> String {
    let mut out = String::new();
    if findings.is_empty() {
        out.push_str("audit: clean (0 findings)\n");
    } else {
        out.push_str(&format!("audit: {} finding(s)\n", findings.len()));
        for f in findings {
            out.push_str(&format!("  [{:?} L{}] {}\n", f.severity, f.line, f.message));
        }
    }
    out.push_str(&occupancy_map(layout));
    out
}

fn redact_unrevealed_lies(
    scene: &[(String, Op)],
    revealed: &BTreeSet<&str>,
) -> Vec<(String, Op)> {
    scene
        .iter()
        .filter(|(_, op)| match op {
            Op::Mark { target, hidden: true, .. } => revealed.contains(target.as_str()),
            _ => true,
        })
        .cloned()
        .collect()
}

fn union_bounds(acc: Option<(f32, f32, f32, f32)>, next: (f32, f32, f32, f32)) -> Option<(f32, f32, f32, f32)> {
    if !next.0.is_finite() || !next.1.is_finite() || !next.2.is_finite() || !next.3.is_finite() {
        return acc;
    }
    let clamped = (
        next.0.clamp(0.0, STAGE_SIZE),
        next.1.clamp(0.0, STAGE_SIZE),
        next.2.clamp(0.0, STAGE_SIZE),
        next.3.clamp(0.0, STAGE_SIZE),
    );
    Some(match acc {
        Some((x0, y0, x1, y1)) => (
            x0.min(clamped.0),
            y0.min(clamped.1),
            x1.max(clamped.2),
            y1.max(clamped.3),
        ),
        None => clamped,
    })
}

/// Leak-free diff between two stage snapshots. Strictly redacts unrevealed hidden `lie why:`
/// rationales and targets, and reports added/removed/modified IDs, `changedBounds`, and `percentChanged`.
pub fn diff_report(prev: &[(String, Op)], curr: &[(String, Op)]) -> String {
    use std::collections::BTreeMap;

    let revealed = revealed_targets(curr);
    let prev_safe = redact_unrevealed_lies(prev, &revealed);
    let curr_safe = redact_unrevealed_lies(curr, &revealed);

    let prev_map: BTreeMap<&str, &Op> = prev_safe
        .iter()
        .filter_map(|(_, op)| op.key().map(|k| (k, op)))
        .collect();
    let curr_map: BTreeMap<&str, &Op> = curr_safe
        .iter()
        .filter_map(|(_, op)| op.key().map(|k| (k, op)))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();

    for (id, op) in &curr_map {
        match prev_map.get(id) {
            None => added.push(*id),
            Some(old) if old != op => modified.push(*id),
            Some(_) => {}
        }
    }
    for id in prev_map.keys() {
        if !curr_map.contains_key(id) {
            removed.push(*id);
        }
    }

    if added.is_empty() && removed.is_empty() && modified.is_empty() {
        return "diff: no changes\nchangedBounds: none\npercentChanged: 0.0%\n".to_string();
    }

    let prev_layout = LayoutState::from_scene(&prev_safe);
    let curr_layout = LayoutState::from_scene(&curr_safe);
    let mut bounds: Option<(f32, f32, f32, f32)> = None;
    for id in added.iter().chain(removed.iter()).chain(modified.iter()) {
        if let Some(r) = prev_layout.get(id) {
            bounds = union_bounds(bounds, r.bounds());
        }
        if let Some(r) = curr_layout.get(id) {
            bounds = union_bounds(bounds, r.bounds());
        }
    }
    // Full-viewport ops without a pinned LayoutState box (Embed, Field) cover the whole stage.
    let (x0, y0, x1, y1) = bounds.unwrap_or((0.0, 0.0, STAGE_SIZE, STAGE_SIZE));
    let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    let pct = (area / (STAGE_SIZE * STAGE_SIZE) * 100.0).clamp(0.0, 100.0);

    let mut out = format!(
        "diff: +{} added, -{} removed, ~{} modified\n",
        added.len(),
        removed.len(),
        modified.len()
    );
    if !added.is_empty() {
        out.push_str(&format!("added: {}\n", added.join(", ")));
    }
    if !removed.is_empty() {
        out.push_str(&format!("removed: {}\n", removed.join(", ")));
    }
    if !modified.is_empty() {
        out.push_str(&format!("modified: {}\n", modified.join(", ")));
    }
    out.push_str(&format!(
        "changedBounds: [{x0:.0}, {y0:.0}, {x1:.0}, {y1:.0}]\npercentChanged: {pct:.1}%\n"
    ));
    out
}
