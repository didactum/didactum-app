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
use std::sync::OnceLock;

use stage::layout::{LayoutState, PlacedRect, STAGE_SIZE};
use stage::page::escape_html;
use stage::{Finding, Op, Session};

use crate::spoilers::redact_hidden_why_text;

const PANEL_W: f32 = 420.0;
const PANEL_H: f32 = 280.0;
const PANEL_GAP: f32 = 14.0;
const MAX_PANELS: usize = 4;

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

/// Summary of visual/contrast/overlap diagnostics produced alongside a filmstrip or audit.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualDiagnostics {
    pub overlap_pairs: Vec<(String, String)>,
    pub clipped_ids: Vec<String>,
    pub text_contrast_ratio: f32,
    pub contrast_hint: String,
    pub hidden_lie_count: usize,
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

/// Computes visual diagnostics (overlaps, clipping, contrast ratio, hidden lie count) for a slice.
pub fn analyze_visuals(slice: &[(String, Op)]) -> VisualDiagnostics {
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
    VisualDiagnostics {
        overlap_pairs,
        clipped_ids,
        text_contrast_ratio: ratio,
        contrast_hint,
        hidden_lie_count,
    }
}

/// Builds a rich contact-sheet SVG representing the sheet (at a specific `beat`, or up to
/// `MAX_PANELS` key beats).
///
/// Features:
/// - Real labels (`<text>` rendered with system fonts via `usvg::FontdbResolver`)
/// - Distinct shapes per op kind (cards, sliders/handles with thumbs, arrows, text blocks, sensory pills)
/// - Red dashed overlap bounding boxes + `OVERLAP` badges when objects collide
/// - Contrast hint pill in the header
/// - Strict pre-reveal redaction: hidden `mark ID lie why:"..."` NEVER changes a node's color
///   or prints `why` before an explicit `mark ID reveal`!
pub fn render_filmstrip_svg(session: &Session, beat: Option<u32>) -> String {
    let panels = beat_snapshots(session.scene(), beat);
    let count = panels.len().max(1);
    let total_w = (count as f32) * PANEL_W + ((count.saturating_sub(1)) as f32) * PANEL_GAP;
    let total_h = PANEL_H;

    let mut out = String::with_capacity(4096);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" viewBox=\"0 0 {total_w:.0} {total_h:.0}\">"
    ));
    // Arrowhead marker for directed links.
    out.push_str(
        "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"8\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto-start-reverse\"><path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#6ea8fe\"/></marker></defs>",
    );
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" fill=\"{BG_CANVAS}\"/>"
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
    let diag = analyze_visuals(slice);
    let sx = (PANEL_W - 28.0) / STAGE_SIZE;
    let sy = (PANEL_H - 54.0) / STAGE_SIZE;
    let pad_x = ox + 14.0;
    let pad_y = 34.0;

    // Panel frame
    out.push_str(&format!(
        "<rect x=\"{ox:.1}\" y=\"0\" width=\"{PANEL_W:.1}\" height=\"{PANEL_H:.1}\" rx=\"10\" fill=\"{BG_PANEL}\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1.5\"/>"
    ));

    // Scene title + panel header + contrast hint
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
        "<text x=\"{:.1}\" y=\"20\" fill=\"{TEXT_FILL}\" font-size=\"12\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        ox + 12.0,
        escape_html(&header_title)
    ));

    let contrast_pill = if diag.overlap_pairs.is_empty() {
        diag.contrast_hint.clone()
    } else {
        format!("OVERLAP ({}) · {}", diag.overlap_pairs.len(), diag.contrast_hint)
    };
    let pill_color = if diag.overlap_pairs.is_empty() {
        MUTED_TEXT
    } else {
        OVERLAP_STROKE
    };
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"20\" text-anchor=\"end\" fill=\"{pill_color}\" font-size=\"9.5\" font-family=\"Helvetica, Arial, sans-serif\">{}</text>",
        ox + PANEL_W - 12.0,
        escape_html(&truncate_label(&contrast_pill, 28))
    ));
    out.push_str(&format!(
        "<line x1=\"{:.1}\" y1=\"28\" x2=\"{:.1}\" y2=\"28\" stroke=\"{BORDER_PANEL}\" stroke-width=\"1\"/>",
        ox + 8.0,
        ox + PANEL_W - 8.0
    ));

    // Index visual metadata by node id (never including hidden lie rationale!).
    let mut node_meta: BTreeMap<&str, NodeVisual<'_>> = BTreeMap::new();
    let mut audio_count = 0usize;
    let mut pulse_count = 0usize;
    let mut field_exprs: Vec<&str> = Vec::new();
    let mut embed_count = 0usize;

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
            Op::Embed { .. } => embed_count += 1,
            _ => {}
        }
    }

    let mut centers: HashMap<&str, (f32, f32)> = HashMap::new();
    for rect in layout.rects() {
        centers.insert(rect.id.as_str(), (pad_x + rect.x * sx, pad_y + rect.y * sy));
    }

    let revealed = revealed_targets(slice);
    // Only visible marks highlight a node. Hidden `lie` marks NEVER highlight pre-reveal!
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
                out.push_str(&format!(
                    "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"{LINK_STROKE}\" stroke-width=\"1.8\" marker-end=\"url(#arrow)\"/>"
                ));
                if !label.trim().is_empty() {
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

    // 2. Render each positioned node with real shape + real text label.
    for rect in layout.rects() {
        let x = pad_x + (rect.x - rect.w * 0.5) * sx;
        let y = pad_y + (rect.y - rect.h * 0.5) * sy;
        let w = (rect.w * sx).max(48.0);
        let h = (rect.h * sy).max(24.0);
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
                (y - 6.0).max(30.0)
            ));
            out.push_str(&format!(
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#0b1118\" font-size=\"8\" font-weight=\"bold\" font-family=\"Helvetica, Arial, sans-serif\">OVERLAP</text>",
                x + w - 23.0,
                (y + 3.0).max(39.0)
            ));
        }
    }

    // 3. Sensory footer strip (field shader preview, audio notes, haptic pulses, embeds)
    let mut badges: Vec<(&str, String)> = Vec::new();
    if let Some(expr) = field_exprs.first() {
        badges.push((BADGE_FIELD, format!("shader: {}", truncate_label(expr, 18))));
    }
    if audio_count > 0 {
        badges.push((BADGE_AUDIO, format!("audio: {audio_count} notes")));
    }
    if pulse_count > 0 {
        badges.push((BADGE_PULSE, format!("haptics: {pulse_count} cues")));
    }
    if embed_count > 0 {
        badges.push((LINK_STROKE, format!("kit: {embed_count} widget")));
    }

    let mut bx = ox + 12.0;
    let by = PANEL_H - 18.0;
    for (color, text) in badges {
        let bw = (text.chars().count() as f32 * 5.8 + 14.0).min(130.0);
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
