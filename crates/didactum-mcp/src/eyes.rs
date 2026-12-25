//! Default-on Teacher Eyes (`resvg 0.51` + `tiny-skia 0.12`) PNG filmstrip rasterizer &
//! leak-free visual/text inspector.
//!
//! Renders real labels (via system font loading in `usvg::FontdbResolver`), distinct semantic
//! shapes (nodes, handles/sliders, text callouts, links with arrowheads, audio/pulse/field cues),
//! red overlap warning boxes + badges, and WCAG contrast hints — never blank gray rectangles.
//!
//! Security/Pedagogy invariant: Pre-reveal hidden `lie why:` rationales and hidden lie markers
//! are STRICTLY redacted across ALL modes (`summary`, `audit`, `filmstrip`, SVG, and PNG).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::PI;
use std::sync::OnceLock;

use render::eyes::{audit_visual_tells, AuditBox, VisualTell};
use serde_json::Value;
use stage::layout::{LayoutState, PlacedRect, STAGE_SIZE};
use stage::page::escape_html;
use stage::{Finding, KitTag, Op, Session};

use crate::spoilers::redact_hidden_why_text;

const PANEL_W: f32 = 420.0;
const PANEL_H: f32 = 280.0;
const PANEL_GAP: f32 = 14.0;
const ONION_W: f32 = 640.0;
const ONION_H: f32 = 400.0;
const MAX_PANELS: usize = 4;
const ONION_PREV_COLOR: &str = "#38bdf8";
const ONION_PREV_OPACITY: f32 = 0.32;
const ONION_NEXT_COLOR: &str = "#fbbf24";
const ONION_NEXT_OPACITY: f32 = 0.28;
const GOLDEN_ANGLE_RAD: f64 = 137.507_764 * (PI / 180.0);
const MAX_PREVIEW_INSTANCES: usize = 320;
const MAX_PREVIEW_TRAIL_GHOSTS: usize = 8;

// High-contrast dark slate palette (checked via WCAG relative luminance).
const BG_CANVAS: &str = "#0b1118";
const BG_PANEL: &str = "#141e29";
const BORDER_PANEL: &str = "#2d4054";
const NODE_FILL: &str = "#1f3042";
const NODE_STROKE: &str = "#5882ab";
const HANDLE_FILL: &str = "#1b332e";
const HANDLE_STROKE: &str = "#38b2ac";
const TEXT_FILL: &str = "#f1f5f9";
const MUTED_TEXT: &str = "#a7bed3";
const HIGHLIGHT_STROKE: &str = "#f7b955";
const LINK_STROKE: &str = "#6ea8fe";
const OVERLAP_STROKE: &str = "#f87171";
const OVERLAP_FILL: &str = "#451a1a";
const BADGE_AUDIO: &str = "#c084fc";
const BADGE_FIELD: &str = "#34d399";
const BADGE_PULSE: &str = "#fb923c";

/// Summary of visual/contrast/overlap/tell diagnostics produced alongside a filmstrip, onion, or audit.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualDiagnostics {
    pub overlap_pairs: Vec<(String, String)>,
    pub clipped_ids: Vec<String>,
    pub text_contrast_ratio: f32,
    pub contrast_hint: String,
    pub hidden_lie_count: usize,
    pub occupied_ratio: f32,
    pub accent_colors: Vec<String>,
    pub edge_crowded_ids: Vec<String>,
    pub id_jumps: Vec<(String, f32, f32)>,
    pub tells: Vec<VisualTell>,
}

/// Computes the WCAG 2.1 contrast ratio between two `#RRGGBB` hex colors via `render::eyes`.
pub fn wcag_contrast_ratio(fg_hex: &str, bg_hex: &str) -> f32 {
    render::eyes::wcag_contrast_ratio(fg_hex, bg_hex).unwrap_or(1.0) as f32
}

/// Collects all hidden (unrevealed) lie `why:` strings so they can be redacted from findings too.
pub fn unrevealed_lie_whys(scene: &[(String, Op)]) -> Vec<&str> {
    let revealed = revealed_targets(scene);
    scene
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark {
                target,
                why: Some(why),
                hidden: true,
                ..
            } if !revealed.contains(target.as_str()) => Some(why.as_str()),
            _ => None,
        })
        .collect()
}

/// Redacts any pre-reveal `lie why:` string from a slice of findings.
pub fn redact_findings(scene: &[(String, Op)], findings: &[Finding]) -> Vec<Finding> {
    let hidden_whys = unrevealed_lie_whys(scene);
    if hidden_whys.is_empty() {
        return findings.to_vec();
    }
    findings
        .iter()
        .map(|f| Finding {
            severity: f.severity,
            line: f.line,
            message: redact_hidden_why_text(&f.message, &hidden_whys),
        })
        .collect()
}

fn rect_to_audit_box(r: &PlacedRect) -> AuditBox {
    AuditBox::new(
        r.id.clone(),
        r.x - r.w * 0.5,
        r.y - r.h * 0.5,
        r.w,
        r.h,
    )
}

fn collect_color_sources(slice: &[(String, Op)]) -> Vec<String> {
    let mut sources = Vec::new();
    for (_, op) in slice {
        match op {
            Op::Svg { svg, .. } => sources.push(svg.clone()),
            Op::Embed {
                tag: KitTag::DidactumKinetic | KitTag::DidactumStack,
                json,
                ..
            } => {
                if let Ok(raw) = serde_json::to_string(json) {
                    sources.push(raw);
                }
            }
            _ => {}
        }
    }
    sources
}

fn scene_beat_boxes(scene: &[(String, Op)]) -> Vec<Vec<AuditBox>> {
    let mut groups: Vec<Vec<AuditBox>> = Vec::new();
    let mut layout = LayoutState::new();
    let mut saw_beat = false;
    for (frame, op) in scene {
        match op {
            Op::Beat { .. } | Op::Gate { .. } => {
                saw_beat = true;
                groups.push(layout.rects().map(rect_to_audit_box).collect());
            }
            _ => layout.apply(frame, op),
        }
    }
    if saw_beat {
        let final_boxes: Vec<AuditBox> = layout.rects().map(rect_to_audit_box).collect();
        if groups.last() != Some(&final_boxes) && !final_boxes.is_empty() {
            groups.push(final_boxes);
        }
    }
    groups
}

type SceneOps = Vec<(String, Op)>;
type BeatSnapshot = (Option<u32>, String, SceneOps);
type FilmstripPanel = (String, SceneOps, f64);

/// Replays `session.log()` (falling back to `session.scene()`) into chronological beat snapshots
/// `(beat_num, label, slice)` so earlier beats retain true pre-move positions for `onion` and `ID_JUMP`.
fn session_beat_snapshots(session: &Session) -> Vec<BeatSnapshot> {
    let mut scene_acc: SceneOps = Vec::new();
    let mut snapshots: Vec<BeatSnapshot> = Vec::new();
    let mut pending_ops = false;

    let apply_op = |acc: &mut Vec<(String, Op)>, frame: &str, op: &Op| match op {
        Op::Clear => acc.retain(|(owner, _)| owner != frame),
        Op::Drop { id } => acc.retain(|(_, held)| held.key() != Some(id.as_str())),
        _ => match op
            .key()
            .and_then(|k| acc.iter_mut().find(|(_, held)| held.key() == Some(k)))
        {
            Some(held) => *held = (frame.to_string(), op.clone()),
            None => acc.push((frame.to_string(), op.clone())),
        },
    };

    if session.log().is_empty() {
        for (frame, op) in session.scene() {
            scene_acc.push((frame.clone(), op.clone()));
            match op {
                Op::Beat { n } => {
                    snapshots.push((Some(*n), format!("beat {n}"), scene_acc.clone()));
                    pending_ops = false;
                }
                Op::Gate { n, wait } => {
                    snapshots.push((Some(*n), format!("gate {n} ({wait})"), scene_acc.clone()));
                    pending_ops = false;
                }
                _ => pending_ops = true,
            }
        }
    } else {
        for delta in session.log() {
            for op in &delta.ops {
                apply_op(&mut scene_acc, &delta.frame, op);
                match op {
                    Op::Beat { n } => {
                        if snapshots
                            .iter()
                            .filter_map(|(b, _, _)| *b)
                            .next_back()
                            .is_some_and(|prev| *n <= prev)
                        {
                            snapshots.clear();
                        }
                        snapshots.push((Some(*n), format!("beat {n}"), scene_acc.clone()));
                        pending_ops = false;
                    }
                    Op::Gate { n, wait } => {
                        if snapshots
                            .iter()
                            .filter_map(|(b, _, _)| *b)
                            .next_back()
                            .is_some_and(|prev| *n <= prev)
                        {
                            snapshots.clear();
                        }
                        snapshots.push((Some(*n), format!("gate {n} ({wait})"), scene_acc.clone()));
                        pending_ops = false;
                    }
                    Op::Clear => {
                        if scene_acc.is_empty() {
                            snapshots.clear();
                            pending_ops = false;
                        }
                    }
                    _ => pending_ops = true,
                }
            }
        }
    }

    if snapshots.is_empty() {
        snapshots.push((None, "live".into(), scene_acc));
    } else if pending_ops && !scene_acc.is_empty() {
        let next_n = snapshots
            .iter()
            .filter_map(|(n, _, _)| *n)
            .max()
            .map(|n| n + 1);
        let label = match next_n {
            Some(n) => format!("beat {n}"),
            None => "live".into(),
        };
        snapshots.push((next_n, label, scene_acc));
    }
    snapshots
}

/// Computes visual diagnostics (overlaps, clipping, contrast ratio, hidden lie count, and the 4
/// deterministic visual-tells checks) for a scene slice.
pub fn analyze_visuals(slice: &[(String, Op)]) -> VisualDiagnostics {
    analyze_visuals_with_beat_boxes(slice, None)
}

/// Computes visual diagnostics for a `Session` (up to optional `beat`), incrementally replaying
/// `session.log()` so pinned coordinates match `Session::layout` and moved/re-created IDs still
/// trigger `ID_JUMP`.
pub fn analyze_session_visuals(session: &Session, beat: Option<u32>) -> VisualDiagnostics {
    let slice = session.beat_slice(beat);
    let mut beat_boxes: Vec<Vec<AuditBox>> = Vec::new();
    if session.log().is_empty() {
        beat_boxes = scene_beat_boxes(&slice);
    } else {
        let mut lay = LayoutState::new();
        let mut last_beat: Option<u32> = None;
        let mut pending = false;
        let mut exceeded_target = false;
        'replay: for delta in session.log() {
            for op in &delta.ops {
                match op {
                    Op::Beat { n } | Op::Gate { n, .. } => {
                        if last_beat.is_some_and(|prev| *n <= prev) {
                            beat_boxes.clear();
                            exceeded_target = false;
                        }
                        if beat.is_some_and(|t| *n > t) {
                            exceeded_target = true;
                            break 'replay;
                        }
                        last_beat = Some(*n);
                        beat_boxes.push(lay.rects().map(rect_to_audit_box).collect());
                        pending = false;
                    }
                    Op::Clear => {
                        lay.apply(&delta.frame, op);
                        if lay.is_empty() {
                            beat_boxes.clear();
                            last_beat = None;
                            pending = false;
                            exceeded_target = false;
                        }
                    }
                    _ => {
                        lay.apply(&delta.frame, op);
                        pending = true;
                    }
                }
            }
        }
        if !exceeded_target && pending && !lay.is_empty() {
            let final_boxes: Vec<AuditBox> = lay.rects().map(rect_to_audit_box).collect();
            if beat_boxes.last() != Some(&final_boxes) {
                beat_boxes.push(final_boxes);
            }
        }
    }
    analyze_visuals_with_beat_boxes(&slice, Some(beat_boxes))
}

fn analyze_visuals_with_beat_boxes(
    slice: &[(String, Op)],
    explicit_beat_boxes: Option<Vec<Vec<AuditBox>>>,
) -> VisualDiagnostics {
    let layout = LayoutState::from_scene(slice);
    let rects: Vec<&PlacedRect> = layout.rects().collect();
    let mut overlap_pairs = Vec::new();
    for (i, a) in rects.iter().enumerate() {
        for b in rects.iter().skip(i + 1) {
            let nested = a.inside_of.as_deref() == Some(b.id.as_str())
                || b.inside_of.as_deref() == Some(a.id.as_str());
            if !nested && a.overlap_ratio(b) > 0.05 {
                overlap_pairs.push((a.id.clone(), b.id.clone()));
            }
        }
    }
    let clipped_ids: Vec<String> = rects
        .iter()
        .filter(|r| r.clips_stage())
        .map(|r| r.id.clone())
        .collect();
    let ratio = wcag_contrast_ratio(TEXT_FILL, NODE_FILL);
    let contrast_hint = if ratio >= 7.0 {
        format!("WCAG AAA ({ratio:.1}:1 text/card)")
    } else if ratio >= 4.5 {
        format!("WCAG AA ({ratio:.1}:1 text/card)")
    } else {
        format!("LOW CONTRAST ({ratio:.1}:1 < 4.5:1)")
    };
    let hidden_lie_count = unrevealed_lie_whys(slice).len();

    let stage_f64 = f64::from(STAGE_SIZE);
    let boxes: Vec<AuditBox> = rects.iter().map(|r| rect_to_audit_box(r)).collect();
    let color_sources_owned = collect_color_sources(slice);
    let color_sources: Vec<&str> = color_sources_owned.iter().map(String::as_str).collect();
    let beat_groups = explicit_beat_boxes.unwrap_or_else(|| scene_beat_boxes(slice));
    let mut pairs: Vec<(&[AuditBox], &[AuditBox])> = Vec::new();
    for win in beat_groups.windows(2) {
        pairs.push((win[0].as_slice(), win[1].as_slice()));
    }

    let occupied_ratio = render::eyes::occupied_area_ratio(&boxes, stage_f64, stage_f64) as f32;
    let edge_crowded_ids = render::eyes::edge_crowded_ids(
        &boxes,
        stage_f64,
        stage_f64,
        render::eyes::EDGE_CROWD_MARGIN_RATIO,
    );
    let accent_colors = render::eyes::extract_saturated_hex_accents(&color_sources);
    let mut id_jumps = Vec::new();
    for (prev, curr) in &pairs {
        for (id, dx, dy) in render::eyes::find_id_jumps(
            prev,
            curr,
            stage_f64,
            stage_f64,
            render::eyes::ID_JUMP_MAX_RATIO,
        ) {
            id_jumps.push((id, dx as f32, dy as f32));
        }
    }
    let tells = audit_visual_tells(&boxes, stage_f64, stage_f64, &color_sources, &pairs);

    VisualDiagnostics {
        overlap_pairs,
        clipped_ids,
        text_contrast_ratio: ratio,
        contrast_hint,
        hidden_lie_count,
        occupied_ratio,
        accent_colors,
        edge_crowded_ids,
        id_jumps,
        tells,
    }
}

/// Formats visual-tells diagnostics into concise lines for `audit`, `filmstrip`, and `onion`.
pub fn format_visual_tells(tells: &[VisualTell]) -> String {
    if tells.is_empty() {
        return String::new();
    }
    let mut out = format!("tells: {}\n", tells.len());
    for t in tells {
        out.push_str(&format!("  {}\n", t.format_line()));
    }
    out
}

/// Formats the header line describing which target, previous, and next beats `onion` composites.
pub fn onion_beat_summary(session: &Session, beat: Option<u32>) -> String {
    let snapshots = session_beat_snapshots(session);
    if snapshots.len() == 1 && has_kinetic_embed(&snapshots[0].2) {
        let period = primary_preview_period(&snapshots[0].2);
        return format!(
            "onion: kinetic t={:.1}s (prev: t=0.0s, next: t={:.1}s)\n",
            period / 3.0,
            2.0 * period / 3.0
        );
    }
    let idx = resolve_onion_index(&snapshots, beat);
    let curr_label = &snapshots[idx].1;
    let prev_label = idx
        .checked_sub(1)
        .map_or("none", |i| snapshots[i].1.as_str());
    let next_label = snapshots
        .get(idx + 1)
        .map_or("none", |s| s.1.as_str());
    format!("onion: {curr_label} (prev: {prev_label}, next: {next_label})\n")
}

fn resolve_onion_index(snapshots: &[BeatSnapshot], beat: Option<u32>) -> usize {
    if snapshots.is_empty() {
        return 0;
    }
    match beat {
        Some(target) => snapshots
            .iter()
            .position(|(n, _, _)| *n == Some(target))
            .or_else(|| snapshots.iter().rposition(|(n, _, _)| n.is_some_and(|b| b <= target)))
            .unwrap_or(snapshots.len() - 1),
        None => snapshots.len() - 1,
    }
}

/// Builds a contact-sheet SVG representing the sheet (at a specific `beat`, or up to `MAX_PANELS`
/// key beats / temporal motion slices for beatless `@kinetic` or spinning `@stack` sheets).
///
/// Features:
/// - Real labels (`<text>` rendered with system fonts via `usvg::FontdbResolver`)
/// - Real vector previews of `@kinetic` (evaluated at panel time `t`) and `@stack` (2.5D Z-slices)
/// - Distinct shapes per op kind (cards, sliders/handles with thumbs, arrows, text blocks, sensory pills)
/// - Red dashed overlap bounding boxes + `OVERLAP` badges + visual-tell summary pill
/// - Contrast hint pill in the header
/// - Strict pre-reveal redaction: hidden `mark ID lie why:"..."` NEVER changes a node's color
///   or prints `why` before an explicit `mark ID reveal`!
pub fn render_filmstrip_svg(session: &Session, beat: Option<u32>) -> String {
    let panels = filmstrip_panels(session, beat);
    let session_diag = analyze_session_visuals(session, beat);
    let count = panels.len().max(1);
    let total_w = (count as f32) * PANEL_W + ((count.saturating_sub(1)) as f32) * PANEL_GAP;
    let total_h = PANEL_H;
    let mut grad_seq = 0usize;

    let mut out = String::with_capacity(8192);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" viewBox=\"0 0 {total_w:.0} {total_h:.0}\">"
    ));
    out.push_str(
        "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"8\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto-start-reverse\"><path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#6ea8fe\"/></marker></defs>",
    );
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" fill=\"{BG_CANVAS}\"/>"
    ));

    for (idx, (label, slice, t_secs)) in panels.iter().enumerate() {
        let ox = (idx as f32) * (PANEL_W + PANEL_GAP);
        let extra_tells = if idx == panels.len().saturating_sub(1) {
            session_diag.tells.as_slice()
        } else {
            &[]
        };
        render_panel(
            &mut out,
            ox,
            0.0,
            PANEL_W,
            PANEL_H,
            label,
            slice,
            *t_secs,
            extra_tells,
            &mut grad_seq,
        );
    }

    out.push_str("</svg>");
    out
}

/// Builds a single onion-skin SVG compositing target beat `K` (or latest beat) at 100% opacity
/// over ghosted `K-1` (cool blue `#38bdf8`, 32% opacity) and `K+1` (warm amber `#fbbf24`, 28% opacity).
///
/// Strictly pre-reveal safe: hidden `mark ID lie why:"..."` NEVER leaks or highlights — not even
/// if `mark ID reveal` appears in future beat `K+1`!
pub fn render_onion_svg(session: &Session, beat: Option<u32>) -> String {
    let snapshots = session_beat_snapshots(session);
    let session_diag = analyze_session_visuals(session, beat);
    let mut grad_seq = 0usize;

    let (header_text, prev_layer, curr_layer, next_layer) =
        if snapshots.len() == 1 && has_kinetic_embed(&snapshots[0].2) {
            let s = &snapshots[0].2;
            let period = primary_preview_period(s);
            let t_prev = 0.0;
            let t_curr = period / 3.0;
            let t_next = 2.0 * period / 3.0;
            let hdr = format!("onion: kinetic t={t_curr:.1}s (prev 0.0s · next {t_next:.1}s)");
            (
                hdr,
                Some((s.as_slice(), t_prev)),
                (s.as_slice(), t_curr),
                Some((s.as_slice(), t_next)),
            )
        } else {
            let idx = resolve_onion_index(&snapshots, beat);
            let period = primary_preview_period(&snapshots[idx].2);
            let dt = (period / 3.0).max(0.5);
            let curr_t = idx as f64 * dt;
            let prev = idx.checked_sub(1).map(|i| (snapshots[i].2.as_slice(), i as f64 * dt));
            let next = snapshots
                .get(idx + 1)
                .map(|s| (s.2.as_slice(), (idx + 1) as f64 * dt));
            let prev_lbl = idx
                .checked_sub(1)
                .map_or("none", |i| snapshots[i].1.as_str());
            let next_lbl = snapshots.get(idx + 1).map_or("none", |s| s.1.as_str());
            let hdr = format!("onion: {} (prev: {prev_lbl}, next: {next_lbl})", snapshots[idx].1);
            (hdr, prev, (snapshots[idx].2.as_slice(), curr_t), next)
        };

    // CRITICAL pre-reveal boundary: only targets revealed at or before target beat `K` may highlight!
    let allowed_revealed = revealed_targets(curr_layer.0);
    let diag = analyze_visuals(curr_layer.0);
    let active_tells = if session_diag.tells.is_empty() {
        &diag.tells
    } else {
        &session_diag.tells
    };

    let mut out = String::with_capacity(8192);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{ONION_W:.0}\" height=\"{ONION_H:.0}\" viewBox=\"0 0 {ONION_W:.0} {ONION_H:.0}\">"
    ));
    out.push_str(
        "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"8\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto-start-reverse\"><path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#6ea8fe\"/></marker></defs>",
    );
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{ONION_W:.0}\" height=\"{ONION_H:.0}\" fill=\"{BG_CANVAS}\"/>"
    ));
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{ONION_W:.1}\" height=\"{ONION_H:.1}\" rx=\"10\" fill=\"{BG_PANEL}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1.5\"/>"
    ));

    // Header bar
    let scene_title = curr_layer
        .0
        .iter()
        .rev()
        .find_map(|(_, op)| match op {
            Op::Scene { title } => Some(title.as_str()),
            _ => None,
        })
        .unwrap_or("Living Sheet");
    out.push_str(&format!(
        "<text x=\"14\" y=\"20\" fill=\"{TEXT_FILL}\" font-size=\"12\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        escape_html(&truncate_label(&format!("{header_text} · {scene_title}"), 52))
    ));

    let status_pill = if !diag.overlap_pairs.is_empty() {
        format!("OVERLAP ({}) · {}", diag.overlap_pairs.len(), diag.contrast_hint)
    } else if !active_tells.is_empty() {
        format!("{} tell(s) · {}", active_tells.len(), diag.contrast_hint)
    } else {
        diag.contrast_hint.clone()
    };
    let pill_color = if !diag.overlap_pairs.is_empty() {
        OVERLAP_STROKE
    } else if !active_tells.is_empty() {
        ONION_NEXT_COLOR
    } else {
        MUTED_TEXT
    };
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"20\" text-anchor=\"end\" fill=\"{pill_color}\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        ONION_W - 14.0,
        escape_html(&truncate_label(&status_pill, 34))
    ));
    out.push_str(&format!(
        "<line x1=\"10\" y1=\"28\" x2=\"{:.1}\" y2=\"28\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1\"/>",
        ONION_W - 10.0
    ));

    // Layer 1: K-1 ghost (cool blue #38bdf8, 32% opacity)
    if let Some((prev_slice, prev_t)) = prev_layer {
        out.push_str(&format!("<g opacity=\"{ONION_PREV_OPACITY:.2}\">"));
        render_scene_contents(
            &mut out,
            0.0,
            0.0,
            ONION_W,
            ONION_H,
            prev_slice,
            prev_t,
            Some(ONION_PREV_COLOR),
            &allowed_revealed,
            &mut grad_seq,
        );
        out.push_str("</g>");
    }

    // Layer 2: K+1 ghost (warm amber #fbbf24, 28% opacity)
    if let Some((next_slice, next_t)) = next_layer {
        out.push_str(&format!("<g opacity=\"{ONION_NEXT_OPACITY:.2}\">"));
        render_scene_contents(
            &mut out,
            0.0,
            0.0,
            ONION_W,
            ONION_H,
            next_slice,
            next_t,
            Some(ONION_NEXT_COLOR),
            &allowed_revealed,
            &mut grad_seq,
        );
        out.push_str("</g>");
    }

    // Layer 3: target beat K at 100% opacity
    render_scene_contents(
        &mut out,
        0.0,
        0.0,
        ONION_W,
        ONION_H,
        curr_layer.0,
        curr_layer.1,
        None,
        &allowed_revealed,
        &mut grad_seq,
    );

    // Footer legend + active visual tell badges
    let mut bx = 14.0_f32;
    let by = ONION_H - 16.0;
    let mut legend = vec![
        (ONION_PREV_COLOR, "prev K-1 (32%)".to_string()),
        (TEXT_FILL, "curr K (100%)".to_string()),
        (ONION_NEXT_COLOR, "next K+1 (28%)".to_string()),
    ];
    for t in active_tells.iter().take(2) {
        legend.push((OVERLAP_STROKE, t.code.as_str().to_string()));
    }
    for (color, text) in legend {
        let bw = (text.chars().count() as f32 * 5.6 + 14.0).min(140.0);
        if bx + bw > ONION_W - 10.0 {
            break;
        }
        out.push_str(&format!(
            "<rect x=\"{bx:.1}\" y=\"{:.1}\" width=\"{bw:.1}\" height=\"14\" rx=\"4\" fill=\"#101923\" stroke=\"{color}\" stroke-width=\"1\"/>",
            by - 10.0
        ));
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{by:.1}\" fill=\"{color}\" font-size=\"8.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
            bx + 6.0,
            escape_html(&text)
        ));
        bx += bw + 6.0;
    }

    out.push_str("</svg>");
    out
}

#[allow(clippy::too_many_arguments)]
fn render_panel(
    out: &mut String,
    ox: f32,
    oy: f32,
    pw: f32,
    ph: f32,
    panel_label: &str,
    slice: &[(String, Op)],
    t_secs: f64,
    extra_tells: &[VisualTell],
    grad_seq: &mut usize,
) {
    let diag = analyze_visuals(slice);
    let tell_count = if extra_tells.is_empty() {
        diag.tells.len()
    } else {
        extra_tells.len()
    };
    let tells_to_show = if extra_tells.is_empty() {
        diag.tells.as_slice()
    } else {
        extra_tells
    };

    // Panel frame
    out.push_str(&format!(
        "<rect x=\"{ox:.1}\" y=\"{oy:.1}\" width=\"{pw:.1}\" height=\"{ph:.1}\" rx=\"10\" fill=\"{BG_PANEL}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1.5\"/>"
    ));

    // Scene title + panel header + contrast/overlap/tell pill
    let scene_title = slice
        .iter()
        .rev()
        .find_map(|(_, op)| match op {
            Op::Scene { title } => Some(title.as_str()),
            _ => None,
        })
        .unwrap_or("Living Sheet");

    let header_title = truncate_label(&format!("{panel_label} · {scene_title}"), 32);
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{TEXT_FILL}\" font-size=\"12\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        ox + 12.0,
        oy + 20.0,
        escape_html(&header_title)
    ));

    let contrast_pill = if !diag.overlap_pairs.is_empty() {
        format!("OVERLAP ({}) · {}", diag.overlap_pairs.len(), diag.contrast_hint)
    } else if tell_count > 0 {
        format!("{tell_count} tell(s) · {}", diag.contrast_hint)
    } else {
        diag.contrast_hint.clone()
    };
    let pill_color = if !diag.overlap_pairs.is_empty() {
        OVERLAP_STROKE
    } else if tell_count > 0 {
        ONION_NEXT_COLOR
    } else {
        MUTED_TEXT
    };
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{pill_color}\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        ox + pw - 12.0,
        oy + 20.0,
        escape_html(&truncate_label(&contrast_pill, 28))
    ));
    out.push_str(&format!(
        "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1\"/>",
        ox + 8.0,
        oy + 28.0,
        ox + pw - 8.0,
        oy + 28.0
    ));

    let allowed_revealed = revealed_targets(slice);
    let badges = render_scene_contents(
        out,
        ox,
        oy,
        pw,
        ph,
        slice,
        t_secs,
        None,
        &allowed_revealed,
        grad_seq,
    );

    let mut all_badges = badges;
    for t in tells_to_show.iter().take(2) {
        all_badges.push((OVERLAP_STROKE, t.code.as_str().to_string()));
    }

    let mut bx = ox + 12.0;
    let by = oy + ph - 18.0;
    for (color, text) in all_badges {
        let bw = (text.chars().count() as f32 * 5.8 + 14.0).min(130.0);
        if bx + bw > ox + pw - 8.0 {
            break;
        }
        out.push_str(&format!(
            "<rect x=\"{bx:.1}\" y=\"{:.1}\" width=\"{bw:.1}\" height=\"14\" rx=\"4\" fill=\"#101923\" stroke=\"{color}\" stroke-width=\"1\"/>",
            by - 10.0
        ));
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{by:.1}\" fill=\"{color}\" font-size=\"8.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
            bx + 6.0,
            escape_html(&text)
        ));
        bx += bw + 6.0;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_scene_contents(
    out: &mut String,
    ox: f32,
    oy: f32,
    pw: f32,
    ph: f32,
    slice: &[(String, Op)],
    t_secs: f64,
    tint: Option<&str>,
    allowed_revealed: &BTreeSet<&str>,
    grad_seq: &mut usize,
) -> Vec<(&'static str, String)> {
    let layout = LayoutState::from_scene(slice);
    let diag = analyze_visuals(slice);
    let sx = (pw - 28.0) / STAGE_SIZE;
    let sy = (ph - 62.0) / STAGE_SIZE;
    let pad_x = ox + 14.0;
    let pad_y = oy + 34.0;

    let mut node_meta: BTreeMap<&str, NodeVisual<'_>> = BTreeMap::new();
    let mut audio_count = 0usize;
    let mut pulse_count = 0usize;
    let mut field_exprs: Vec<&str> = Vec::new();
    let mut visual_embeds: Vec<(KitTag, &Value)> = Vec::new();
    let mut other_embed_count = 0usize;

    for (_, op) in slice {
        match op {
            Op::Put { id, label, feel, .. } => {
                node_meta.insert(
                    id.as_str(),
                    NodeVisual::Card {
                        label: if label.is_empty() { id.as_str() } else { label.as_str() },
                        feel: feel.map(|f| format!("{f:?}").to_lowercase()),
                    },
                );
            }
            Op::Text { id, text, .. } => {
                node_meta.insert(id.as_str(), NodeVisual::TextBlock { text: text.as_str() });
            }
            Op::Svg { id, label, svg, width, height, .. } => {
                node_meta.insert(
                    id.as_str(),
                    NodeVisual::Svg {
                        label: if label.is_empty() { id.as_str() } else { label.as_str() },
                        svg: svg.as_str(),
                        width: *width,
                        height: *height,
                    },
                );
            }
            Op::Handle {
                id,
                param,
                min,
                max,
                value,
                label,
                ..
            } => {
                let ratio = if (max - min).abs() > f64::EPSILON {
                    ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
                } else {
                    0.5
                };
                node_meta.insert(
                    id.as_str(),
                    NodeVisual::Handle {
                        label: if label.is_empty() { param.as_str() } else { label.as_str() },
                        ratio,
                        value: *value,
                    },
                );
            }
            Op::Note { .. } => audio_count += 1,
            Op::Pulse { .. } => pulse_count += 1,
            Op::Field { expr, .. } => field_exprs.push(expr.as_str()),
            Op::Embed { tag, json, .. } => match tag {
                KitTag::DidactumKinetic | KitTag::DidactumStack => visual_embeds.push((*tag, json)),
                _ => other_embed_count += 1,
            },
            _ => {}
        }
    }

    // 0. Real vector previews for @kinetic and @stack embeds (full inner canvas, split if multiple).
    let mut kinetic_badge = false;
    let mut stack_badge = false;
    if !visual_embeds.is_empty() {
        let embed_x = ox + 12.0;
        let embed_y = oy + 34.0;
        let embed_w = pw - 24.0;
        let embed_h = ph - 68.0;
        let gap = 6.0_f32;
        let n = visual_embeds.len() as f32;
        let slot_w = ((embed_w - gap * (n - 1.0)) / n).max(32.0);
        for (i, (tag, json)) in visual_embeds.iter().enumerate() {
            let ex = embed_x + (i as f32) * (slot_w + gap);
            match tag {
                KitTag::DidactumKinetic => {
                    kinetic_badge = true;
                    render_kinetic_preview(
                        out, json, ex, embed_y, slot_w, embed_h, t_secs, tint, grad_seq,
                    );
                }
                KitTag::DidactumStack => {
                    stack_badge = true;
                    render_stack_preview(out, json, ex, embed_y, slot_w, embed_h, t_secs, tint);
                }
                _ => {}
            }
        }
    }

    let mut centers: HashMap<&str, (f32, f32)> = HashMap::new();
    for rect in layout.rects() {
        let (cx, cy) = (rect.x as f32, rect.y as f32);
        centers.insert(rect.id.as_str(), (pad_x + cx * sx, pad_y + cy * sy));
    }

    // Only visible marks (or marks explicitly revealed at or before beat K) highlight a node.
    let highlighted: BTreeSet<&str> = slice
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark { target, hidden: false, .. } => Some(target.as_str()),
            Op::Mark { target, hidden: true, .. } if allowed_revealed.contains(target.as_str()) => {
                Some(target.as_str())
            }
            _ => None,
        })
        .collect();

    let overlapping_ids: BTreeSet<&str> = diag
        .overlap_pairs
        .iter()
        .flat_map(|(a, b)| [a.as_str(), b.as_str()])
        .collect();

    // 1. Links underneath nodes with arrowheads and optional midpoint labels.
    for (_, op) in slice {
        if let Op::Link { from, to, label, .. } = op {
            if let (Some(&(x1, y1)), Some(&(x2, y2))) =
                (centers.get(from.as_str()), centers.get(to.as_str()))
            {
                let lstroke = tint.unwrap_or(LINK_STROKE);
                let marker = if tint.is_none() {
                    " marker-end=\"url(#arrow)\""
                } else {
                    ""
                };
                out.push_str(&format!(
                    "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"{lstroke}\" stroke-width=\"1.8\"{marker}/>"
                ));
                if tint.is_none() && !label.trim().is_empty() {
                    let mx = (x1 + x2) * 0.5;
                    let my = (y1 + y2) * 0.5 - 4.0;
                    out.push_str(&format!(
                        "<text x=\"{mx:.1}\" y=\"{my:.1}\" text-anchor=\"middle\" fill=\"{MUTED_TEXT}\" font-size=\"9\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                        escape_html(&truncate_label(label, 18))
                    ));
                }
            }
        }
    }

    // 2. Render each positioned node with real shape + real text label (or ghost outline in onion).
    for rect in layout.rects() {
        let (left, top, right, bottom) = rect.bounds();
        let x = pad_x + left * sx;
        let y = pad_y + top * sy;
        let w = ((right - left) * sx).max(48.0);
        let h = ((bottom - top) * sy).max(24.0);
        if let Some(ghost_color) = tint {
            out.push_str(&format!(
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"{ghost_color}\" fill-opacity=\"0.35\" stroke=\"{ghost_color}\" stroke-width=\"1.8\" stroke-dasharray=\"4,2\"/>"
            ));
            continue;
        }
        let is_overlap = overlapping_ids.contains(rect.id.as_str());
        let is_highlight = highlighted.contains(rect.id.as_str());

        let (fill, stroke, dash) = if is_overlap {
            (OVERLAP_FILL, OVERLAP_STROKE, " stroke-dasharray=\"4,2\"")
        } else if is_highlight {
            (NODE_FILL, HIGHLIGHT_STROKE, "")
        } else if matches!(node_meta.get(rect.id.as_str()), Some(NodeVisual::Handle { .. })) {
            (HANDLE_FILL, HANDLE_STROKE, "")
        } else {
            (NODE_FILL, NODE_STROKE, "")
        };

        match node_meta.get(rect.id.as_str()) {
            Some(NodeVisual::Handle { label, ratio, value }) => {
                out.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"8\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1.6\"{dash}/>"
                ));
                let track_x = x + 8.0;
                let track_w = (w - 16.0).max(16.0);
                let track_y = y + h - 7.0;
                let thumb_x = track_x + track_w * (*ratio);
                out.push_str(&format!(
                    "<line x1=\"{track_x:.1}\" y1=\"{track_y:.1}\" x2=\"{:.1}\" y2=\"{track_y:.1}\" stroke=\"#2c5e58\" stroke-width=\"3\" stroke-linecap=\"round\"/>",
                    track_x + track_w
                ));
                out.push_str(&format!(
                    "<circle cx=\"{thumb_x:.1}\" cy=\"{track_y:.1}\" r=\"4\" fill=\"{HANDLE_STROKE}\" stroke=\"{TEXT_FILL}\" stroke-width=\"1\"/>"
                ));
                let caption = format!("{} = {:.2}", truncate_label(label, 12), value);
                out.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT_FILL}\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    x + w * 0.5,
                    y + 12.0,
                    escape_html(&caption)
                ));
            }
            Some(NodeVisual::TextBlock { text }) => {
                out.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"4\" fill=\"#182534\" stroke=\"{stroke}\" stroke-width=\"1.2\"{dash}/>"
                ));
                out.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT_FILL}\" font-size=\"10\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    x + w * 0.5,
                    y + h * 0.5 + 3.5,
                    escape_html(&truncate_label(text, 24))
                ));
            }
            Some(NodeVisual::Svg { label, svg, width, height }) => {
                let header_h = if h >= 36.0 { 13.0 } else { 0.0 };
                out.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"#f8fafc\" stroke=\"{stroke}\" stroke-width=\"1.6\"{dash}/>"
                ));
                if header_h > 0.0 {
                    out.push_str(&format!(
                        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{header_h:.1}\" rx=\"4\" fill=\"{NODE_FILL}\"/>"
                    ));
                    out.push_str(&format!(
                        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT_FILL}\" font-size=\"8.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                        x + w * 0.5,
                        y + 9.5,
                        escape_html(&truncate_label(label, 28))
                    ));
                }
                let inner_x = x + 3.0;
                let inner_y = y + header_h + 2.0;
                let inner_w = (w - 6.0).max(16.0);
                let inner_h = (h - header_h - 4.0).max(14.0);
                if let Some(nested) = embed_nested_svg(svg, inner_x, inner_y, inner_w, inner_h, *width, *height) {
                    out.push_str(&nested);
                } else {
                    out.push_str(&format!(
                        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#0f172a\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                        x + w * 0.5,
                        inner_y + inner_h * 0.5 + 3.0,
                        escape_html(&truncate_label(label, 24))
                    ));
                }
            }
            Some(NodeVisual::Card { label, feel }) => {
                out.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1.6\"{dash}/>"
                ));
                let shown = match feel {
                    Some(f) => format!("{} [{f}]", truncate_label(label, 16)),
                    None => truncate_label(label, 20),
                };
                out.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT_FILL}\" font-size=\"10.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    x + w * 0.5,
                    y + h * 0.5 + 3.5,
                    escape_html(&shown)
                ));
            }
            None => {
                out.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1.5\"{dash}/>"
                ));
                out.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT_FILL}\" font-size=\"10\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                    x + w * 0.5,
                    y + h * 0.5 + 3.5,
                    escape_html(&truncate_label(&rect.id, 18))
                ));
            }
        }

        if is_overlap {
            out.push_str(&format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"46\" height=\"12\" rx=\"3\" fill=\"{OVERLAP_STROKE}\"/>",
                x + w - 46.0,
                (y - 6.0).max(oy + 30.0)
            ));
            out.push_str(&format!(
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#0b1118\" font-size=\"8\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">OVERLAP</text>",
                x + w - 23.0,
                (y + 3.0).max(oy + 39.0)
            ));
        }
    }

    let mut badges: Vec<(&'static str, String)> = Vec::new();
    if kinetic_badge {
        badges.push((BADGE_FIELD, format!("kinetic t={t_secs:.1}s")));
    }
    if stack_badge {
        badges.push((ONION_PREV_COLOR, "stack 2.5D".to_string()));
    }
    if let Some(expr) = field_exprs.first() {
        badges.push((BADGE_FIELD, format!("shader: {}", truncate_label(expr, 18))));
    }
    if audio_count > 0 {
        badges.push((BADGE_AUDIO, format!("audio: {audio_count} notes")));
    }
    if pulse_count > 0 {
        badges.push((BADGE_PULSE, format!("haptics: {pulse_count} cues")));
    }
    if other_embed_count > 0 {
        badges.push((LINK_STROKE, format!("kit: {other_embed_count} widget")));
    }
    badges
}

enum NodeVisual<'a> {
    Card { label: &'a str, feel: Option<String> },
    TextBlock { text: &'a str },
    Svg { label: &'a str, svg: &'a str, width: f32, height: f32 },
    Handle { label: &'a str, ratio: f32, value: f64 },
}

fn find_tag_end(tag_slice: &str) -> Option<usize> {
    let bytes = tag_slice.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
    }
    None
}

fn extract_xmlns_attrs(open_tag: &str) -> Vec<(String, String)> {
    let bytes = open_tag.as_bytes();
    let mut out = Vec::new();
    // Skip `<svg`
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == name_start {
            break;
        }
        let name = &open_tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            continue;
        }
        let q = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != q {
            i += 1;
        }
        let val = &open_tag[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if name.starts_with("xmlns:") {
            out.push((name.to_string(), val.to_string()));
        }
    }
    out
}

fn embed_nested_svg(
    raw_svg: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fallback_w: f32,
    fallback_h: f32,
) -> Option<String> {
    let svg_start = raw_svg.find("<svg")?;
    let rest = &raw_svg[svg_start..];
    let open_end = find_tag_end(rest)?;
    let open_tag = &rest[..open_end];
    let is_self_closing = open_tag.trim_end().ends_with('/');
    let inner = if is_self_closing {
        ""
    } else {
        let after_open = &rest[open_end + 1..];
        let close_idx = after_open.rfind("</svg>")?;
        &after_open[..close_idx]
    };

    let view_box = extract_attr(open_tag, "viewBox").unwrap_or_else(|| {
        let vw = if fallback_w.is_finite() && fallback_w > 0.0 {
            fallback_w
        } else {
            240.0
        };
        let vh = if fallback_h.is_finite() && fallback_h > 0.0 {
            fallback_h
        } else {
            120.0
        };
        format!("0 0 {vw:.1} {vh:.1}")
    });

    let mut ns_attrs = String::new();
    for (ns_name, ns_val) in extract_xmlns_attrs(open_tag) {
        ns_attrs.push(' ');
        ns_attrs.push_str(&ns_name);
        ns_attrs.push_str("=\"");
        ns_attrs.push_str(&escape_html(&ns_val));
        ns_attrs.push('"');
    }

    Some(format!(
        "<svg x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" viewBox=\"{}\" preserveAspectRatio=\"xMidYMid meet\"{ns_attrs}>{inner}</svg>",
        escape_html(&view_box)
    ))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let needle = name.as_bytes();
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let start = j + 1;
                    if let Some(rel) = bytes[start..].iter().position(|&b| b == quote) {
                        return Some(tag[start..start + rel].to_string());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn revealed_targets(scene: &[(String, Op)]) -> BTreeSet<&str> {
    scene
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark {
                target,
                mark,
                hidden: false,
                ..
            } if mark == "reveal" => Some(target.as_str()),
            _ => None,
        })
        .collect()
}

fn truncate_label(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut s: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn beat_snapshots(
    scene: &[(String, Op)],
    target_beat: Option<u32>,
) -> Vec<(String, Vec<(String, Op)>)> {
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

/// Rasterizes a filmstrip SVG string into PNG bytes using cached system fonts and hardened
/// `render::eyes::safe_usvg_options()` / `safe_usvg_resolvers_with_font()` (never default resolvers).
#[cfg(feature = "eyes")]
pub fn rasterize_filmstrip_svg_png(svg: &str) -> Result<Vec<u8>, String> {
    static FONT_RESOLVER: OnceLock<resvg::usvg::FontdbResolver> = OnceLock::new();
    let font_resolver = FONT_RESOLVER.get_or_init(resvg::usvg::FontdbResolver::system);

    let options = render::eyes::safe_usvg_options();
    let resolvers = render::eyes::safe_usvg_resolvers_with_font(font_resolver);
    let tree = resvg::usvg::Tree::from_str(svg, &options, &resolvers)
        .map_err(|e| format!("SVG parse failed: {e}"))?;
    let size = tree.size().to_int_size();
    let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).ok_or_else(|| {
        format!(
            "failed to allocate tiny-skia pixmap ({}x{})",
            size.width(),
            size.height()
        )
    })?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
    pixmap
        .encode_png()
        .map_err(|e| format!("PNG encode failed: {e}"))
}

#[cfg(not(feature = "eyes"))]
pub fn rasterize_filmstrip_svg_png(_svg: &str) -> Result<Vec<u8>, String> {
    Err("eyes feature is disabled".to_string())
}

fn has_kinetic_embed(slice: &[(String, Op)]) -> bool {
    slice.iter().any(|(_, op)| {
        matches!(
            op,
            Op::Embed {
                tag: KitTag::DidactumKinetic,
                ..
            }
        )
    })
}

fn stack_spin_speed(slice: &[(String, Op)]) -> f64 {
    slice
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed {
                tag: KitTag::DidactumStack,
                json,
                ..
            } => json.get("spin").and_then(Value::as_f64),
            _ => None,
        })
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn primary_preview_period(slice: &[(String, Op)]) -> f64 {
    for (_, op) in slice {
        if let Op::Embed {
            tag: KitTag::DidactumKinetic,
            json,
            ..
        } = op
        {
            if let Some(ev) = json
                .get("motions")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(|m| m.get("every").and_then(Value::as_f64)))
                .filter(|v| v.is_finite() && *v > 0.05)
            {
                return ev.clamp(0.6, 12.0);
            }
            if let Some(ev) = json
                .get("bars")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().find_map(|b| {
                        let step_count = b.get("steps").and_then(Value::as_array).map_or(1, Vec::len);
                        b.get("every")
                            .and_then(Value::as_f64)
                            .map(|e| e * step_count.max(1) as f64)
                    })
                })
                .filter(|v| v.is_finite() && *v > 0.05)
            {
                return ev.clamp(0.6, 12.0);
            }
        }
    }
    4.0
}

fn filmstrip_panels(session: &Session, target_beat: Option<u32>) -> Vec<FilmstripPanel> {
    let raw = beat_snapshots(session.scene(), target_beat);
    if target_beat.is_none() && raw.len() == 1 && raw[0].0 == "live" {
        if has_kinetic_embed(&raw[0].1) {
            let period = primary_preview_period(&raw[0].1);
            return [0.0, period / 3.0, 2.0 * period / 3.0]
                .into_iter()
                .map(|t| (format!("t={t:.1}s"), raw[0].1.clone(), t))
                .collect();
        }
        if stack_spin_speed(&raw[0].1).abs() > 0.1 {
            return [0.0, 1.5, 3.0]
                .into_iter()
                .map(|t| (format!("t={t:.1}s"), raw[0].1.clone(), t))
                .collect();
        }
    }
    let period = raw
        .last()
        .map_or(4.0, |(_, s)| primary_preview_period(s));
    let dt = (period / raw.len().max(1) as f64).max(0.5);
    raw.into_iter()
        .enumerate()
        .map(|(i, (lbl, slice))| (lbl, slice, i as f64 * dt))
        .collect()
}

fn sanitize_svg_color(raw: &str, fallback: &str) -> String {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return s.to_string();
        }
    } else if !s.is_empty()
        && s.len() <= 24
        && s.bytes().all(|b| b.is_ascii_alphabetic())
        && !s.eq_ignore_ascii_case("theme")
        && !s.eq_ignore_ascii_case("auto")
    {
        return s.to_string();
    }
    fallback.to_string()
}

fn hsl_to_hex(hue_deg: f64, sat: f64, light: f64) -> String {
    let h = hue_deg.rem_euclid(360.0) / 60.0;
    let s = sat.clamp(0.0, 1.0);
    let l = light.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c * 0.5;
    let to_u8 = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", to_u8(r1), to_u8(g1), to_u8(b1))
}

fn shade_hex_color(raw: &str, factor: f64) -> String {
    let clean = sanitize_svg_color(raw, "#38bdf8");
    let Some(hex) = clean.strip_prefix('#') else {
        return clean;
    };
    let rgb = match hex.len() {
        3 | 4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok();
            let g = u8::from_str_radix(&hex[1..2], 16).ok();
            let b = u8::from_str_radix(&hex[2..3], 16).ok();
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) => Some((r * 17, g * 17, b * 17)),
                _ => None,
            }
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok();
            let g = u8::from_str_radix(&hex[2..4], 16).ok();
            let b = u8::from_str_radix(&hex[4..6], 16).ok();
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) => Some((r, g, b)),
                _ => None,
            }
        }
        _ => None,
    };
    if let Some((r, g, b)) = rgb {
        let f = factor.clamp(0.15, 1.4);
        let ch = |c: u8| (f64::from(c) * f).clamp(0.0, 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", ch(r), ch(g), ch(b))
    } else {
        clean
    }
}

#[derive(Clone, Copy)]
struct MotionPose {
    dx: f64,
    dy: f64,
    rot_deg: f64,
    scale: f64,
    opacity: f64,
    hue_shift: f64,
}

impl Default for MotionPose {
    fn default() -> Self {
        Self {
            dx: 0.0,
            dy: 0.0,
            rot_deg: 0.0,
            scale: 1.0,
            opacity: 1.0,
            hue_shift: 0.0,
        }
    }
}

fn eval_ease_ramp(ease: &str, u: f64) -> f64 {
    let x = u.clamp(0.0, 1.0);
    match ease {
        "in_out" => {
            if x < 0.5 {
                2.0 * x * x
            } else {
                1.0 - (-2.0 * x + 2.0).powi(2) * 0.5
            }
        }
        "bounce" => (x * PI).sin().abs(),
        "sine" => 0.5 - 0.5 * (x * PI).cos(),
        _ => x,
    }
}

fn eval_motion_pose(motions: &[&Value], t_secs: f64, inst_idx: usize, count: usize) -> MotionPose {
    let mut pose = MotionPose::default();
    for m in motions {
        let kind = m.get("kind").and_then(Value::as_str).unwrap_or("");
        let every = m
            .get("every")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(4.0);
        let ease = m.get("ease").and_then(Value::as_str).unwrap_or("sine");
        let one_by_one = m.get("oneByOne").and_then(Value::as_bool).unwrap_or(false);
        let stagger = m.get("stagger").and_then(Value::as_f64).unwrap_or(0.0);
        let phase_offset = if one_by_one && count > 1 {
            (inst_idx as f64 / count as f64) * every
        } else {
            inst_idx as f64 * stagger
        };
        let u = ((t_secs - phase_offset) / every).rem_euclid(1.0);
        let wave01 = 0.5 - 0.5 * (u * 2.0 * PI).cos();
        let wave_s = (u * 2.0 * PI).sin();

        match kind {
            "spin" => {
                let by = m.get("by").and_then(Value::as_f64).unwrap_or(360.0);
                pose.rot_deg += by * eval_ease_ramp(ease, u);
            }
            "pulse" => {
                let to = m.get("to").and_then(Value::as_f64).unwrap_or(1.25);
                pose.scale *= 1.0 + (to - 1.0) * wave01;
            }
            "sway" => {
                let by = m.get("by").and_then(Value::as_f64).unwrap_or(20.0);
                pose.rot_deg += by * wave_s;
            }
            "orbit" => {
                let r = m.get("radius").and_then(Value::as_f64).unwrap_or(30.0);
                let ang = u * 2.0 * PI;
                pose.dx += r * ang.cos();
                pose.dy += r * ang.sin();
            }
            "drift" => {
                let dx = m.get("dx").and_then(Value::as_f64).unwrap_or(20.0);
                let dy = m.get("dy").and_then(Value::as_f64).unwrap_or(0.0);
                pose.dx += dx * wave_s;
                pose.dy += dy * wave_s;
            }
            "bounce" => {
                let dy = m.get("dy").and_then(Value::as_f64).unwrap_or(20.0).abs();
                pose.dy -= dy * (u * PI).sin().abs();
            }
            "fade" => {
                let to = m.get("to").and_then(Value::as_f64).unwrap_or(0.35).clamp(0.05, 1.0);
                pose.opacity *= to + (1.0 - to) * (1.0 - wave01);
            }
            "flash" => {
                pose.opacity *= if u < 0.25 { 1.0 } else { 0.4 };
            }
            "shift_color" => {
                pose.hue_shift += u * 360.0;
            }
            _ => {}
        }
    }
    pose.scale = pose.scale.clamp(0.08, 6.0);
    pose.opacity = pose.opacity.clamp(0.05, 1.0);
    pose
}

#[allow(clippy::too_many_arguments)]
fn emit_kinetic_shape_svg(
    out: &mut String,
    shape: &Value,
    cx: f64,
    cy: f64,
    rot_deg: f64,
    scale: f64,
    opacity_mul: f64,
    fill_override: Option<&str>,
    tint: Option<&str>,
    grad_seq: &mut usize,
) {
    let kind = shape.get("kind").and_then(Value::as_str).unwrap_or("circle");
    let base_op = shape.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
    let op = (base_op * opacity_mul).clamp(0.03, 1.0);
    let sw = shape.get("sw").and_then(Value::as_f64).unwrap_or(1.5).clamp(0.0, 20.0);

    let (fill_attr, stroke_attr) = if let Some(ghost) = tint {
        (ghost.to_string(), ghost.to_string())
    } else if let Some(over) = fill_override {
        let s = shape
            .get("stroke")
            .and_then(Value::as_str)
            .map(|c| sanitize_svg_color(c, over))
            .unwrap_or_else(|| "none".to_string());
        (over.to_string(), s)
    } else if let (Some(gf), Some(gt)) = (
        shape.get("gradFrom").and_then(Value::as_str),
        shape.get("gradTo").and_then(Value::as_str),
    ) {
        *grad_seq += 1;
        let gid = format!("kg{}", *grad_seq);
        let c1 = sanitize_svg_color(gf, "#38bdf8");
        let c2 = sanitize_svg_color(gt, "#a78bfa");
        out.push_str(&format!(
            "<defs><linearGradient id=\"{gid}\" x1=\"0%\" y1=\"0%\" x2=\"100%\" y2=\"100%\"><stop offset=\"0%\" stop-color=\"{c1}\"/><stop offset=\"100%\" stop-color=\"{c2}\"/></linearGradient></defs>"
        ));
        let s = shape
            .get("stroke")
            .and_then(Value::as_str)
            .map(|c| sanitize_svg_color(c, "#f8fafc"))
            .unwrap_or_else(|| "none".to_string());
        (format!("url(#{gid})"), s)
    } else {
        let f = shape
            .get("fill")
            .and_then(Value::as_str)
            .map(|c| sanitize_svg_color(c, "#38bdf8"))
            .unwrap_or_else(|| "#38bdf8".to_string());
        let s = shape
            .get("stroke")
            .and_then(Value::as_str)
            .map(|c| sanitize_svg_color(c, "#e2e8f0"))
            .unwrap_or_else(|| "none".to_string());
        (f, s)
    };

    let xf = format!(
        "transform=\"translate({cx:.2},{cy:.2}) rotate({rot_deg:.2}) scale({scale:.3})\" opacity=\"{op:.3}\""
    );
    let r = shape.get("r").and_then(Value::as_f64).unwrap_or(18.0).clamp(0.5, 800.0);
    let w = shape.get("w").and_then(Value::as_f64).unwrap_or(r * 2.2).clamp(1.0, 1200.0);
    let h = shape.get("h").and_then(Value::as_f64).unwrap_or(r * 1.4).clamp(1.0, 1200.0);

    match kind {
        "circle" => out.push_str(&format!(
            "<circle r=\"{r:.2}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>"
        )),
        "ellipse" => out.push_str(&format!(
            "<ellipse rx=\"{:.2}\" ry=\"{:.2}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>",
            w * 0.5,
            h * 0.5
        )),
        "rect" => out.push_str(&format!(
            "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{w:.2}\" height=\"{h:.2}\" rx=\"3\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>",
            -w * 0.5,
            -h * 0.5
        )),
        "ring" => {
            let th = shape
                .get("thickness")
                .and_then(Value::as_f64)
                .unwrap_or(4.0)
                .clamp(0.5, 60.0);
            let ring_stroke = if stroke_attr == "none" {
                &fill_attr
            } else {
                &stroke_attr
            };
            out.push_str(&format!(
                "<circle r=\"{r:.2}\" fill=\"none\" stroke=\"{ring_stroke}\" stroke-width=\"{th:.2}\" {xf}/>"
            ));
        }
        "star" => {
            let pts = shape.get("points").and_then(Value::as_u64).unwrap_or(5).clamp(3, 32) as usize;
            let inner = shape
                .get("inner")
                .and_then(Value::as_f64)
                .unwrap_or(r * 0.45)
                .clamp(0.5, r);
            let mut d = String::new();
            for i in 0..(pts * 2) {
                let rad = if i % 2 == 0 { r } else { inner };
                let a = (i as f64) * PI / (pts as f64) - PI * 0.5;
                if i > 0 {
                    d.push(' ');
                }
                d.push_str(&format!("{:.2},{:.2}", rad * a.cos(), rad * a.sin()));
            }
            out.push_str(&format!(
                "<polygon points=\"{d}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>"
            ));
        }
        "polygon" => {
            let sides = shape.get("sides").and_then(Value::as_u64).unwrap_or(6).clamp(3, 32) as usize;
            let mut d = String::new();
            for i in 0..sides {
                let a = (i as f64) * 2.0 * PI / (sides as f64) - PI * 0.5;
                if i > 0 {
                    d.push(' ');
                }
                d.push_str(&format!("{:.2},{:.2}", r * a.cos(), r * a.sin()));
            }
            out.push_str(&format!(
                "<polygon points=\"{d}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>"
            ));
        }
        "petal" => {
            let pw = shape.get("w").and_then(Value::as_f64).unwrap_or(r * 0.8).clamp(1.0, 400.0);
            let ph = shape.get("h").and_then(Value::as_f64).unwrap_or(r * 2.0).clamp(2.0, 600.0);
            out.push_str(&format!(
                "<path d=\"M 0 {:.2} Q {:.2} 0 0 {:.2} Q {:.2} 0 0 {:.2} Z\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>",
                -ph * 0.5,
                pw * 0.65,
                ph * 0.5,
                -pw * 0.65,
                -ph * 0.5
            ));
        }
        "arc" => {
            let from_deg = shape.get("fromDeg").and_then(Value::as_f64).unwrap_or(0.0);
            let to_deg = shape.get("toDeg").and_then(Value::as_f64).unwrap_or(180.0);
            let sweep = (to_deg - from_deg).clamp(-359.0, 359.0);
            let a0 = from_deg.to_radians();
            let a1 = (from_deg + sweep).to_radians();
            let large = usize::from(sweep.abs() > 180.0);
            let sweep_flag = usize::from(sweep >= 0.0);
            let arc_stroke = if stroke_attr == "none" {
                &fill_attr
            } else {
                &stroke_attr
            };
            let th = shape
                .get("thickness")
                .and_then(Value::as_f64)
                .unwrap_or(sw.max(2.0))
                .clamp(0.5, 40.0);
            out.push_str(&format!(
                "<path d=\"M {:.2} {:.2} A {r:.2} {r:.2} 0 {large} {sweep_flag} {:.2} {:.2}\" fill=\"none\" stroke=\"{arc_stroke}\" stroke-width=\"{th:.2}\" stroke-linecap=\"round\" {xf}/>",
                r * a0.cos(),
                r * a0.sin(),
                r * a1.cos(),
                r * a1.sin()
            ));
        }
        "line" => {
            let lstroke = if stroke_attr == "none" {
                &fill_attr
            } else {
                &stroke_attr
            };
            out.push_str(&format!(
                "<line x1=\"{:.2}\" y1=\"0\" x2=\"{:.2}\" y2=\"0\" stroke=\"{lstroke}\" stroke-width=\"{:.2}\" stroke-linecap=\"round\" {xf}/>",
                -w * 0.5,
                w * 0.5,
                sw.max(1.5)
            ));
        }
        "wave" => {
            let waves = shape.get("waves").and_then(Value::as_u64).unwrap_or(3).clamp(1, 16) as f64;
            let amp = (h * 0.35).clamp(2.0, 120.0);
            let mut pts = String::new();
            let samples = 28usize;
            for i in 0..=samples {
                let u = i as f64 / samples as f64;
                let px = (u - 0.5) * w;
                let py = (u * waves * 2.0 * PI).sin() * amp;
                if i > 0 {
                    pts.push(' ');
                }
                pts.push_str(&format!("{px:.2},{py:.2}"));
            }
            let wstroke = if stroke_attr == "none" {
                &fill_attr
            } else {
                &stroke_attr
            };
            out.push_str(&format!(
                "<polyline points=\"{pts}\" fill=\"none\" stroke=\"{wstroke}\" stroke-width=\"{:.2}\" stroke-linecap=\"round\" {xf}/>",
                sw.max(1.5)
            ));
        }
        "text" => {
            let label = shape.get("text").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!(
                "<text text-anchor=\"middle\" dominant-baseline=\"central\" fill=\"{fill_attr}\" font-size=\"{:.1}\" font-family=\"Helvetica, Arial, sans-serif\" {xf}>{}</text>",
                (r * 0.9).clamp(8.0, 42.0),
                escape_html(&truncate_label(label, 28))
            ));
        }
        _ => out.push_str(&format!(
            "<circle r=\"{r:.2}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{sw:.2}\" {xf}/>"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_kinetic_preview(
    out: &mut String,
    json: &Value,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    t_secs: f64,
    tint: Option<&str>,
    grad_seq: &mut usize,
) {
    let view = json.get("view").and_then(Value::as_array);
    let vw = view
        .and_then(|v| v.first())
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 1.0)
        .unwrap_or(480.0);
    let vh = view
        .and_then(|v| v.get(1))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 1.0)
        .unwrap_or(270.0);
    let bg = sanitize_svg_color(
        json.get("bg").and_then(Value::as_str).unwrap_or("#080a14"),
        "#080a14",
    );

    if tint.is_none() {
        out.push_str(&format!(
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"{bg}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1\"/>"
        ));
    }

    let empty_vec = Vec::new();
    let shapes = json.get("shapes").and_then(Value::as_array).unwrap_or(&empty_vec);
    let repeats = json.get("repeats").and_then(Value::as_array).unwrap_or(&empty_vec);
    let bars = json.get("bars").and_then(Value::as_array).unwrap_or(&empty_vec);
    let motions = json.get("motions").and_then(Value::as_array).unwrap_or(&empty_vec);
    let sliders = json.get("sliders").and_then(Value::as_array).unwrap_or(&empty_vec);

    let shape_map: HashMap<&str, &Value> = shapes
        .iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(|id| (id, s)))
        .collect();
    let repeated_sources: BTreeSet<&str> = repeats
        .iter()
        .filter_map(|r| r.get("source").and_then(Value::as_str))
        .collect();
    let mut motions_by_target: HashMap<&str, Vec<&Value>> = HashMap::new();
    for m in motions {
        if let Some(target) = m.get("target").and_then(Value::as_str) {
            motions_by_target.entry(target).or_default().push(m);
        }
    }

    out.push_str(&format!(
        "<svg x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" viewBox=\"0 0 {vw:.1} {vh:.1}\" preserveAspectRatio=\"xMidYMid meet\">"
    ));

    let vcx = vw * 0.5;
    let vcy = vh * 0.5;

    // 1. Repeats (phyllotaxis spiral, ring, fan, row, grid)
    for rep in repeats {
        let rep_id = rep.get("id").and_then(Value::as_str).unwrap_or("");
        let src_id = rep.get("source").and_then(Value::as_str).unwrap_or("");
        let Some(shape) = shape_map.get(src_id) else {
            continue;
        };
        let count = rep
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(12)
            .clamp(1, MAX_PREVIEW_INSTANCES as u64) as usize;
        let layout = rep.get("layout").and_then(Value::as_str).unwrap_or("ring");
        let radius = rep
            .get("radius")
            .and_then(Value::as_f64)
            .unwrap_or(vw.min(vh) * 0.30);
        let spacing = rep.get("spacing").and_then(Value::as_f64).unwrap_or(8.0);
        let gap = rep.get("gap").and_then(Value::as_f64).unwrap_or(spacing.max(16.0));
        let cols = rep
            .get("cols")
            .and_then(Value::as_u64)
            .unwrap_or((count as f64).sqrt().ceil().max(1.0) as u64)
            .max(1) as usize;
        let facing_out = rep.get("facingOut").and_then(Value::as_bool).unwrap_or(false);
        let hue_from = rep.get("hueFrom").and_then(Value::as_f64);
        let hue_to = rep.get("hueTo").and_then(Value::as_f64);
        let scale_step = rep.get("scaleStep").and_then(Value::as_f64).unwrap_or(1.0);

        let target_motions = motions_by_target
            .get(rep_id)
            .or_else(|| motions_by_target.get(src_id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for i in 0..count {
            let fi = i as f64;
            let (mut lx, mut ly, mut base_rot) = match layout {
                "spiral" => {
                    let ang = fi * GOLDEN_ANGLE_RAD;
                    let rad = spacing * fi.sqrt();
                    (rad * ang.cos(), rad * ang.sin(), ang.to_degrees())
                }
                "fan" => {
                    let frac = if count > 1 { fi / (count - 1) as f64 } else { 0.5 };
                    let ang = (-70.0 + 140.0 * frac).to_radians();
                    (radius * ang.cos(), radius * ang.sin(), ang.to_degrees())
                }
                "row" => {
                    let total_w = (count.saturating_sub(1)) as f64 * gap;
                    (fi * gap - total_w * 0.5, 0.0, 0.0)
                }
                "grid" => {
                    let rows = count.div_ceil(cols);
                    let c = i % cols;
                    let r = i / cols;
                    let total_w = (cols.saturating_sub(1)) as f64 * gap;
                    let total_h = (rows.saturating_sub(1)) as f64 * gap;
                    (c as f64 * gap - total_w * 0.5, r as f64 * gap - total_h * 0.5, 0.0)
                }
                _ => {
                    let ang = 2.0 * PI * fi / count as f64;
                    (radius * ang.cos(), radius * ang.sin(), ang.to_degrees())
                }
            };
            if !facing_out {
                base_rot = 0.0;
            }
            lx += shape.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            ly += shape.get("y").and_then(Value::as_f64).unwrap_or(0.0);

            let pose = eval_motion_pose(target_motions, t_secs, i, count);
            let inst_scale = (scale_step.powi(i.min(32) as i32) * pose.scale).clamp(0.15, 4.0);
            let fill_over = match (hue_from, hue_to) {
                (Some(h0), Some(h1)) => {
                    let frac = if count > 1 { fi / (count - 1) as f64 } else { 0.0 };
                    Some(hsl_to_hex(h0 + (h1 - h0) * frac + pose.hue_shift, 0.78, 0.62))
                }
                (Some(h0), None) => Some(hsl_to_hex(h0 + pose.hue_shift, 0.78, 0.62)),
                _ => None,
            };
            emit_kinetic_shape_svg(
                out,
                shape,
                vcx + lx + pose.dx,
                vcy + ly + pose.dy,
                base_rot + pose.rot_deg,
                inst_scale,
                pose.opacity,
                fill_over.as_deref(),
                tint,
                grad_seq,
            );
        }
    }

    // 2. Standalone shapes (plus subtle motion trails when configured)
    for shape in shapes {
        let sid = shape.get("id").and_then(Value::as_str).unwrap_or("");
        if repeated_sources.contains(sid) {
            continue;
        }
        let sx = shape.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let sy = shape.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        let target_motions = motions_by_target.get(sid).map(Vec::as_slice).unwrap_or(&[]);

        if tint.is_none() {
            if let Some((trail_n, trail_gap)) = target_motions.iter().find_map(|m| {
                let t = m.get("trail").and_then(Value::as_u64)?;
                let g = m.get("trailGap").and_then(Value::as_f64).unwrap_or(0.04);
                Some((t.min(MAX_PREVIEW_TRAIL_GHOSTS as u64) as usize, g))
            }) {
                for g in (1..=trail_n).rev() {
                    let gt = t_secs - g as f64 * trail_gap;
                    let gpose = eval_motion_pose(target_motions, gt, 0, 1);
                    let fade = 0.45 * (1.0 - g as f64 / (trail_n + 1) as f64);
                    emit_kinetic_shape_svg(
                        out,
                        shape,
                        vcx + sx + gpose.dx,
                        vcy + sy + gpose.dy,
                        gpose.rot_deg,
                        gpose.scale,
                        gpose.opacity * fade,
                        None,
                        None,
                        grad_seq,
                    );
                }
            }
        }

        let pose = eval_motion_pose(target_motions, t_secs, 0, 1);
        emit_kinetic_shape_svg(
            out,
            shape,
            vcx + sx + pose.dx,
            vcy + sy + pose.dy,
            pose.rot_deg,
            pose.scale,
            pose.opacity,
            None,
            tint,
            grad_seq,
        );
    }

    // 3. Algorithmic data bars (with animated `steps` at `t_secs`)
    for bar in bars {
        let every = bar
            .get("every")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(0.6);
        let active_vals = bar
            .get("steps")
            .and_then(Value::as_array)
            .filter(|s| !s.is_empty())
            .and_then(|steps| {
                let idx = (t_secs / every).floor().rem_euclid(steps.len() as f64) as usize;
                steps.get(idx).and_then(Value::as_array)
            })
            .or_else(|| bar.get("values").and_then(Value::as_array));
        let Some(vals) = active_vals.filter(|v| !v.is_empty()) else {
            continue;
        };
        let max_v = vals
            .iter()
            .filter_map(Value::as_f64)
            .map(f64::abs)
            .fold(1.0_f64, f64::max);
        let h0 = bar.get("hueFrom").and_then(Value::as_f64).unwrap_or(195.0);
        let h1 = bar.get("hueTo").and_then(Value::as_f64).unwrap_or(285.0);
        let plot_w = vw * 0.76;
        let plot_h = vh * 0.66;
        let left = vw * 0.12;
        let base_y = vh * 0.84;
        let slot = plot_w / vals.len() as f64;
        let bw = (slot * 0.72).max(2.0);
        for (i, v) in vals.iter().enumerate() {
            let val = v.as_f64().unwrap_or(0.0).abs();
            let bh = ((val / max_v) * plot_h).max(3.0);
            let bx = left + i as f64 * slot + (slot - bw) * 0.5;
            let by = base_y - bh;
            let frac = if vals.len() > 1 {
                i as f64 / (vals.len() - 1) as f64
            } else {
                0.0
            };
            let fill = tint
                .map(str::to_string)
                .unwrap_or_else(|| hsl_to_hex(h0 + (h1 - h0) * frac, 0.78, 0.62));
            out.push_str(&format!(
                "<rect x=\"{bx:.2}\" y=\"{by:.2}\" width=\"{bw:.2}\" height=\"{bh:.2}\" rx=\"2\" fill=\"{fill}\"/>"
            ));
        }
    }

    // 4. Compact slider pills (hidden on onion ghosts)
    if tint.is_none() && !sliders.is_empty() {
        let mut sx = 10.0;
        let sy = vh - 12.0;
        for sl in sliders.iter().take(4) {
            let lbl = sl.get("label").and_then(Value::as_str).unwrap_or("s");
            let val = sl.get("value").and_then(Value::as_f64).unwrap_or(0.0);
            let txt = format!("{}: {:.0}", truncate_label(lbl, 10), val);
            let tw = txt.chars().count() as f64 * 5.2 + 12.0;
            if sx + tw > vw - 8.0 {
                break;
            }
            out.push_str(&format!(
                "<rect x=\"{sx:.1}\" y=\"{:.1}\" width=\"{tw:.1}\" height=\"14\" rx=\"4\" fill=\"#0f172a\" fill-opacity=\"0.82\" stroke=\"#38bdf8\" stroke-width=\"0.8\"/>",
                sy - 10.0
            ));
            out.push_str(&format!(
                "<text x=\"{:.1}\" y=\"{sy:.1}\" fill=\"#e2e8f0\" font-size=\"8.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                sx + 6.0,
                escape_html(&txt)
            ));
            sx += tw + 6.0;
        }
    }

    out.push_str("</svg>");
}

#[allow(clippy::too_many_arguments)]
fn render_stack_preview(
    out: &mut String,
    json: &Value,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    t_secs: f64,
    tint: Option<&str>,
) {
    let view = json.get("view").and_then(Value::as_array);
    let vw = view
        .and_then(|v| v.first())
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 1.0)
        .unwrap_or(420.0);
    let vh = view
        .and_then(|v| v.get(1))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 1.0)
        .unwrap_or(320.0);
    let bg = sanitize_svg_color(
        json.get("bg").and_then(Value::as_str).unwrap_or("#0b1118"),
        "#0b1118",
    );
    let angle = json.get("angle").and_then(Value::as_f64).unwrap_or(35.0);
    let spin = json.get("spin").and_then(Value::as_f64).unwrap_or(0.0);
    let tilt = json
        .get("tilt")
        .and_then(Value::as_f64)
        .unwrap_or(0.55)
        .clamp(0.05, 1.0);
    let step = json
        .get("step")
        .and_then(Value::as_f64)
        .unwrap_or(6.0)
        .clamp(0.5, 64.0);
    let explode = json
        .get("explode")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let depth_shade = json.get("depthShade").and_then(Value::as_bool).unwrap_or(true);

    if tint.is_none() {
        out.push_str(&format!(
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"6\" fill=\"{bg}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1\"/>"
        ));
    }

    let empty_vec = Vec::new();
    let mut slices: Vec<&Value> = json
        .get("slices")
        .and_then(Value::as_array)
        .unwrap_or(&empty_vec)
        .iter()
        .collect();
    slices.sort_by(|a, b| {
        let za = a.get("z").and_then(Value::as_f64).unwrap_or(0.0);
        let zb = b.get("z").and_then(Value::as_f64).unwrap_or(0.0);
        za.total_cmp(&zb)
    });

    out.push_str(&format!(
        "<svg x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" viewBox=\"0 0 {vw:.1} {vh:.1}\" preserveAspectRatio=\"xMidYMid meet\">"
    ));

    if slices.is_empty() {
        out.push_str("</svg>");
        return;
    }

    let z_min = slices
        .first()
        .and_then(|s| s.get("z").and_then(Value::as_f64))
        .unwrap_or(0.0);
    let z_max = slices
        .last()
        .and_then(|s| s.get("z").and_then(Value::as_f64))
        .unwrap_or(z_min);
    let z_span = (z_max - z_min).max(1.0);
    let z_mid = 0.5 * (z_min + z_max);
    let dz_raw = step * (1.0 + explode * 3.5);

    // Estimate extent to auto-fit tall multi-slice revolution stacks cleanly inside the preview.
    let mut max_r = 24.0_f64;
    for sl in &slices {
        if let Some(shapes) = sl.get("shapes").and_then(Value::as_array) {
            for sh in shapes {
                let rr = sh
                    .get("r")
                    .and_then(Value::as_f64)
                    .or_else(|| sh.get("rx").and_then(Value::as_f64))
                    .or_else(|| sh.get("w").and_then(Value::as_f64).map(|v| v * 0.6))
                    .unwrap_or(0.0);
                max_r = max_r.max(rr);
            }
        }
    }
    let est_h = (z_max - z_min) * dz_raw + max_r * 2.0 * tilt;
    let est_w = max_r * 2.2;
    let fit_scale = ((vh * 0.84) / est_h.max(1.0))
        .min((vw * 0.84) / est_w.max(1.0))
        .clamp(0.18, 1.35);

    let eff_angle = angle + spin * t_secs;
    let theta = eff_angle.to_radians();
    let cos_a = theta.cos();
    let sin_a = theta.sin();
    let cx = vw * 0.5;
    let cy = vh * 0.52;

    let project = |px: f64, py: f64, slice_y: f64| -> (f64, f64) {
        let rx = px * cos_a - py * sin_a;
        let ry = px * sin_a + py * cos_a;
        (cx + rx * fit_scale, slice_y + ry * tilt * fit_scale)
    };
    let fmt_poly = |pts: &[(f64, f64)]| -> String {
        let mut s = String::new();
        for (i, (px, py)) in pts.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(&format!("{px:.1},{py:.1}"));
        }
        s
    };

    for sl in &slices {
        let z = sl.get("z").and_then(Value::as_f64).unwrap_or(0.0);
        let depth_t = (z - z_min) / z_span;
        let slice_y = cy - (z - z_mid) * dz_raw * fit_scale;
        let base_color = sanitize_svg_color(
            sl.get("color").and_then(Value::as_str).unwrap_or("#38bdf8"),
            "#38bdf8",
        );
        let sl_opacity = sl
            .get("opacity")
            .and_then(Value::as_f64)
            .unwrap_or(0.92)
            .clamp(0.08, 1.0);
        let shade = if depth_shade && tint.is_none() {
            0.48 + 0.52 * depth_t
        } else {
            1.0
        };
        let Some(shapes) = sl.get("shapes").and_then(Value::as_array) else {
            continue;
        };
        for sh in shapes {
            let kind = sh.get("kind").and_then(Value::as_str).unwrap_or("circle");
            let ox = sh.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let oy = sh.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let raw_c = sh
                .get("color")
                .and_then(Value::as_str)
                .map(|c| sanitize_svg_color(c, &base_color))
                .unwrap_or_else(|| base_color.clone());
            let fill = tint
                .map(str::to_string)
                .unwrap_or_else(|| shade_hex_color(&raw_c, shade));
            let stroke = if let Some(g) = tint {
                g.to_string()
            } else {
                sh.get("stroke")
                    .and_then(Value::as_str)
                    .map(|c| sanitize_svg_color(c, "#e2e8f0"))
                    .unwrap_or_else(|| "#e2e8f0".to_string())
            };
            let stroke_op = if tint.is_some() { 0.85 } else { 0.35 };

            match kind {
                "circle" => {
                    let r = sh.get("r").and_then(Value::as_f64).unwrap_or(40.0).clamp(0.5, 1000.0);
                    let pts: Vec<(f64, f64)> = (0..32)
                        .map(|i| {
                            let a = 2.0 * PI * i as f64 / 32.0;
                            project(ox + r * a.cos(), oy + r * a.sin(), slice_y)
                        })
                        .collect();
                    out.push_str(&format!(
                        "<polygon points=\"{}\" fill=\"{fill}\" fill-opacity=\"{sl_opacity:.2}\" stroke=\"{stroke}\" stroke-opacity=\"{stroke_op:.2}\" stroke-width=\"0.9\"/>",
                        fmt_poly(&pts)
                    ));
                }
                "ring" => {
                    let r = sh.get("r").and_then(Value::as_f64).unwrap_or(50.0).clamp(0.5, 1000.0);
                    let inner = sh
                        .get("inner")
                        .and_then(Value::as_f64)
                        .unwrap_or(r * 0.6)
                        .clamp(0.0, r);
                    let mut d = String::new();
                    for i in 0..32 {
                        let a = 2.0 * PI * i as f64 / 32.0;
                        let (px, py) = project(ox + r * a.cos(), oy + r * a.sin(), slice_y);
                        d.push_str(if i == 0 { "M" } else { " L" });
                        d.push_str(&format!("{px:.1} {py:.1}"));
                    }
                    d.push_str(" Z");
                    if inner > 0.2 {
                        for i in (0..32).rev() {
                            let a = 2.0 * PI * i as f64 / 32.0;
                            let (px, py) =
                                project(ox + inner * a.cos(), oy + inner * a.sin(), slice_y);
                            d.push_str(if i == 31 { " M" } else { " L" });
                            d.push_str(&format!("{px:.1} {py:.1}"));
                        }
                        d.push_str(" Z");
                    }
                    out.push_str(&format!(
                        "<path d=\"{d}\" fill=\"{fill}\" fill-rule=\"evenodd\" fill-opacity=\"{sl_opacity:.2}\" stroke=\"{stroke}\" stroke-opacity=\"{stroke_op:.2}\" stroke-width=\"0.9\"/>"
                    ));
                }
                "rect" => {
                    let rw = sh.get("w").and_then(Value::as_f64).unwrap_or(80.0) * 0.5;
                    let rh = sh.get("h").and_then(Value::as_f64).unwrap_or(50.0) * 0.5;
                    let pts = [
                        project(ox - rw, oy - rh, slice_y),
                        project(ox + rw, oy - rh, slice_y),
                        project(ox + rw, oy + rh, slice_y),
                        project(ox - rw, oy + rh, slice_y),
                    ];
                    out.push_str(&format!(
                        "<polygon points=\"{}\" fill=\"{fill}\" fill-opacity=\"{sl_opacity:.2}\" stroke=\"{stroke}\" stroke-opacity=\"{stroke_op:.2}\" stroke-width=\"0.9\"/>",
                        fmt_poly(&pts)
                    ));
                }
                "ellipse" => {
                    let rx = sh.get("rx").and_then(Value::as_f64).unwrap_or(60.0).clamp(0.5, 1000.0);
                    let ry = sh.get("ry").and_then(Value::as_f64).unwrap_or(36.0).clamp(0.5, 1000.0);
                    let pts: Vec<(f64, f64)> = (0..32)
                        .map(|i| {
                            let a = 2.0 * PI * i as f64 / 32.0;
                            project(ox + rx * a.cos(), oy + ry * a.sin(), slice_y)
                        })
                        .collect();
                    out.push_str(&format!(
                        "<polygon points=\"{}\" fill=\"{fill}\" fill-opacity=\"{sl_opacity:.2}\" stroke=\"{stroke}\" stroke-opacity=\"{stroke_op:.2}\" stroke-width=\"0.9\"/>",
                        fmt_poly(&pts)
                    ));
                }
                "polygon" => {
                    if let Some(raw_pts) = sh.get("pts").and_then(Value::as_array) {
                        let pts: Vec<(f64, f64)> = raw_pts
                            .iter()
                            .filter_map(|p| {
                                let arr = p.as_array()?;
                                Some(project(
                                    arr.first()?.as_f64()?,
                                    arr.get(1)?.as_f64()?,
                                    slice_y,
                                ))
                            })
                            .collect();
                        if pts.len() >= 3 {
                            out.push_str(&format!(
                                "<polygon points=\"{}\" fill=\"{fill}\" fill-opacity=\"{sl_opacity:.2}\" stroke=\"{stroke}\" stroke-opacity=\"{stroke_op:.2}\" stroke-width=\"0.9\"/>",
                                fmt_poly(&pts)
                            ));
                        }
                    }
                }
                "dot" => {
                    let r = (sh.get("r").and_then(Value::as_f64).unwrap_or(4.0) * fit_scale).max(2.0);
                    let (px, py) = project(ox, oy, slice_y);
                    out.push_str(&format!(
                        "<circle cx=\"{px:.1}\" cy=\"{py:.1}\" r=\"{r:.1}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"0.8\"/>"
                    ));
                    if tint.is_none() {
                        if let Some(lbl) = sh.get("label").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            out.push_str(&format!(
                                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"#e2e8f0\" font-size=\"9\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
                                px + r + 4.0,
                                py + 3.0,
                                escape_html(&truncate_label(lbl, 16))
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if tint.is_none() {
        let cap = format!("{:.0}° · {} slices", eff_angle.rem_euclid(360.0), slices.len());
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"#a7bed3\" font-size=\"10\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
            vw - 10.0,
            vh - 10.0,
            escape_html(&cap)
        ));
    }

    out.push_str("</svg>");
}

/// Renders an onion-skin PNG (raw PNG bytes starting with `\x89PNG\r\n\x1a\n`) via `resvg 0.51`.
pub fn try_render_onion_png_bytes(
    session: &Session,
    beat: Option<u32>,
) -> Result<Vec<u8>, String> {
    let svg = render_onion_svg(session, beat);
    rasterize_filmstrip_svg_png(&svg)
}

/// Renders the onion-skin PNG encoded as standard base64, returning an explicit error on failure.
pub fn try_render_onion_png_b64(session: &Session, beat: Option<u32>) -> Result<String, String> {
    let png = try_render_onion_png_bytes(session, beat)?;
    Ok(base64_encode(&png))
}

/// Renders a real PNG filmstrip (raw PNG bytes starting with `\x89PNG\r\n\x1a\n`) via `resvg 0.51`
/// + `tiny-skia 0.12`, returning an explicit error when SVG parsing or PNG encoding fails.
pub fn try_render_filmstrip_png_bytes(
    session: &Session,
    beat: Option<u32>,
) -> Result<Vec<u8>, String> {
    let svg = render_filmstrip_svg(session, beat);
    rasterize_filmstrip_svg_png(&svg)
}

/// Renders the PNG filmstrip encoded as standard base64, returning an explicit error on failure.
pub fn try_render_filmstrip_png_b64(session: &Session, beat: Option<u32>) -> Result<String, String> {
    let png = try_render_filmstrip_png_bytes(session, beat)?;
    Ok(base64_encode(&png))
}

/// Renders a real PNG filmstrip (raw PNG bytes starting with `\x89PNG\r\n\x1a\n`) via `resvg 0.51`
/// + `tiny-skia 0.12` using cached system fonts for crisp real labels.
pub fn render_filmstrip_png_bytes(session: &Session, beat: Option<u32>) -> Option<Vec<u8>> {
    try_render_filmstrip_png_bytes(session, beat).ok()
}

/// Renders the PNG filmstrip encoded as standard base64 for MCP `ContentBlock::image`.
pub fn render_filmstrip_png_b64(session: &Session, beat: Option<u32>) -> Option<String> {
    try_render_filmstrip_png_b64(session, beat).ok()
}

/// Standard base64 encoder (zero extra dependencies).
pub fn base64_encode(input: &[u8]) -> String {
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

/// Decodes standard base64 (used in tests and verification).
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte: {b}")),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}
