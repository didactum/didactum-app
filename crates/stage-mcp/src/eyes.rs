//! Teacher Eyes filmstrip builder + optional `resvg` PNG rasterization hook.
//!
//! The pure-Rust SVG contact-sheet generator is always compiled (0 extra deps).
//! Rasterization to base64 PNG is compiled ONLY when `feature = "eyes"` is enabled on `stage-mcp`,
//! keeping `Didactum.app` free of `resvg`/`tiny-skia` via standalone manifest isolation.

use std::collections::{BTreeSet, HashMap};

use stage::layout::{LayoutState, STAGE_SIZE};
use stage::page::escape_html;
use stage::{Op, Session};

const PANEL_W: f32 = 320.0;
const PANEL_H: f32 = 240.0;
const PANEL_GAP: f32 = 12.0;
const MAX_PANELS: usize = 4;

/// Builds a compact contact-sheet SVG representing the stage (at a specific `beat`, or up to
/// `MAX_PANELS` key beats). Hidden misconception-hunt `Mark { hidden: true, why }` ops are NEVER
/// rendered pre-reveal.
pub fn render_filmstrip_svg(session: &Session, beat: Option<u32>) -> String {
    let panels = beat_snapshots(session.scene(), beat);
    let count = panels.len().max(1);
    let total_w = (count as f32) * PANEL_W + ((count.saturating_sub(1)) as f32) * PANEL_GAP;
    let total_h = PANEL_H;

    let mut out = String::with_capacity(2048);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" viewBox=\"0 0 {total_w:.0} {total_h:.0}\">"
    ));
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" fill=\"#0f1419\"/>"
    ));

    for (idx, (label, slice)) in panels.iter().enumerate() {
        let ox = (idx as f32) * (PANEL_W + PANEL_GAP);
        render_panel(&mut out, ox, label, slice);
    }

    out.push_str("</svg>");
    out
}

fn render_panel(out: &mut String, ox: f32, panel_label: &str, slice: &[(String, Op)]) {
    let layout = LayoutState::from_scene(slice);
    let sx = (PANEL_W - 24.0) / STAGE_SIZE;
    let sy = (PANEL_H - 36.0) / STAGE_SIZE;
    let pad_x = ox + 12.0;
    let pad_y = 26.0;

    out.push_str(&format!(
        "<rect x=\"{ox:.1}\" y=\"0\" width=\"{PANEL_W:.1}\" height=\"{PANEL_H:.1}\" rx=\"8\" fill=\"#182028\" stroke=\"#2f3e4e\" stroke-width=\"1.5\"/>"
    ));
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"17\" fill=\"#9fb3c8\" font-size=\"11\" font-family=\"monospace\">{}</text>",
        ox + 10.0,
        escape_html(panel_label)
    ));

    let mut centers: HashMap<&str, (f32, f32)> = HashMap::new();
    for rect in layout.rects() {
        centers.insert(rect.id.as_str(), (pad_x + rect.x * sx, pad_y + rect.y * sy));
    }

    let revealed: BTreeSet<&str> = slice
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark { target, mark, hidden: false, .. } if mark == "reveal" => {
                Some(target.as_str())
            }
            _ => None,
        })
        .collect();

    let highlighted: BTreeSet<&str> = slice
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark { target, hidden: false, .. } => Some(target.as_str()),
            Op::Mark { target, hidden: true, .. } if revealed.contains(target.as_str()) => {
                Some(target.as_str())
            }
            _ => None,
        })
        .collect();

    // Links first so nodes sit cleanly on top.
    for (_, op) in slice {
        if let Op::Link { from, to, .. } = op {
            if let (Some(&(x1, y1)), Some(&(x2, y2))) =
                (centers.get(from.as_str()), centers.get(to.as_str()))
            {
                out.push_str(&format!(
                    "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"#6ea8fe\" stroke-width=\"1.6\"/>"
                ));
            }
        }
    }

    // Nodes (Put / Text / Handle).
    for rect in layout.rects() {
        let x = pad_x + (rect.x - rect.w * 0.5) * sx;
        let y = pad_y + (rect.y - rect.h * 0.5) * sy;
        let w = (rect.w * sx).max(18.0);
        let h = (rect.h * sy).max(14.0);
        let stroke = if highlighted.contains(rect.id.as_str()) {
            "#f7b955"
        } else {
            "#4f6b88"
        };
        out.push_str(&format!(
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"5\" fill=\"#243240\" stroke=\"{stroke}\" stroke-width=\"1.5\"/>"
        ));
    }
}

fn beat_snapshots(scene: &[(String, Op)], target_beat: Option<u32>) -> Vec<(String, Vec<(String, Op)>)> {
    if let Some(target) = target_beat {
        let mut acc = Vec::new();
        for item in scene {
            acc.push(item.clone());
            match &item.1 {
                Op::Beat { n } | Op::Gate { n, .. } if *n >= target => break,
                _ => {}
            }
        }
        return vec![(format!("beat {target}"), acc)];
    }

    let mut snapshots = Vec::new();
    let mut acc = Vec::new();
    for item in scene {
        acc.push(item.clone());
        match &item.1 {
            Op::Beat { n } => snapshots.push((format!("beat {n}"), acc.clone())),
            Op::Gate { n, wait } => snapshots.push((format!("gate {n} ({wait})"), acc.clone())),
            _ => {}
        }
    }
    if snapshots.is_empty() {
        snapshots.push(("live".into(), acc));
    }
    if snapshots.len() > MAX_PANELS {
        // Keep evenly spaced key beats including the last.
        let len = snapshots.len();
        let mut picked = Vec::with_capacity(MAX_PANELS);
        for i in 0..MAX_PANELS {
            let idx = (i * (len - 1)) / (MAX_PANELS - 1);
            picked.push(snapshots[idx].clone());
        }
        return picked;
    }
    snapshots
}

/// Renders a PNG filmstrip as base64 when compiled with `--features eyes`.
/// Returns `None` without the `eyes` feature so heavy raster deps never load by default.
#[cfg(feature = "eyes")]
pub fn render_filmstrip_png_b64(session: &Session, beat: Option<u32>) -> Option<String> {
    let svg = render_filmstrip_svg(session, beat);
    let tree = resvg::usvg::Tree::from_str(
        &svg,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .ok()?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())?;
    resvg::render(&tree, resvg::tiny_skia::Transform::default(), &mut pixmap.as_mut());
    let png = pixmap.encode_png().ok()?;
    Some(base64_encode(&png))
}

#[cfg(not(feature = "eyes"))]
pub fn render_filmstrip_png_b64(_session: &Session, _beat: Option<u32>) -> Option<String> {
    None
}

#[cfg(feature = "eyes")]
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}
