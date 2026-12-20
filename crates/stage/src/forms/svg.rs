//! Safe inline SVG (and concise vector shorthand) form validated by
//! `render::eyes::sanitize_and_validate_svg` (strict parsed-tree `roxmltree` allowlist + hardened `usvg`).
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op, Place};
use crate::page::escape_html;
use crate::script::words;

fn looks_like_stage_directive(line: &str) -> bool {
    if line.contains('<') {
        return false;
    }
    let mut parts = line.split_whitespace();
    let Some(verb) = parts.next() else {
        return false;
    };
    let rest = line[verb.len()..].trim_start();
    match verb {
        "say" => rest.starts_with('"'),
        "sound" => matches!(rest.split_whitespace().next(), Some("rise" | "fall")),
        "mark" | "put" | "link" | "write" | "drop" => !rest.is_empty(),
        "set" => rest.contains(':'),
        _ => false,
    }
}

/// Strips only a standard XML declaration (`<?xml ...?>`), preserving `<!DOCTYPE`,
/// `<!ENTITY`, and other processing instructions (like `<?xml-stylesheet ...?>`) so
/// `render::eyes::sanitize_and_validate_svg` explicitly rejects them.
fn strip_xml_declaration(src: &str) -> &str {
    let s = src.trim();
    if let Some(after) = s.strip_prefix("<?xml") {
        if after.starts_with(|c: char| c.is_ascii_whitespace()) {
            if let Some(end) = after.find("?>") {
                return after[end + 2..].trim_start();
            }
        }
    }
    s
}

fn find_svg_open_tag(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find("<svg") {
        let idx = offset + rel;
        let next = lower.as_bytes().get(idx + 4).copied();
        if matches!(next, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            return Some(idx);
        }
        offset = idx + 4;
    }
    None
}

fn ensure_svg_xmlns(svg: &str) -> String {
    let clean = strip_xml_declaration(svg);
    let clean_lower = clean.to_ascii_lowercase();
    if clean_lower.contains("<!doctype") || clean_lower.contains("<!entity") {
        return clean.to_string();
    }
    let Some(start) = find_svg_open_tag(clean) else {
        return clean.to_string();
    };
    let rest = &clean[start..];
    let Some(end) = rest.find('>') else {
        return clean.to_string();
    };
    let open_tag = &rest[..end];
    if open_tag.contains("xmlns=") {
        clean.to_string()
    } else {
        let mut out = String::with_capacity(clean.len() + 36);
        out.push_str(&clean[..start + 4]);
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
        out.push_str(&clean[start + 4..]);
        out
    }
}

fn parse_concise_vector_fallback(block: &Block<'_>) -> Result<Option<String>, (u32, String)> {
    let mut elements = Vec::new();
    for (n, line) in block.lines() {
        let toks = words(line);
        let w: Vec<&str> = toks.iter().map(String::as_str).collect();
        match w.as_slice() {
            ["circle", cx, cy, r, rest @ ..] => {
                let (Ok(cx), Ok(cy), Ok(r)) = (cx.parse::<f64>(), cy.parse::<f64>(), r.parse::<f64>()) else {
                    return Err((n, format!("Invalid circle coordinates on line {n}.")));
                };
                let fill = rest.first().copied().unwrap_or("#38bdf8");
                elements.push(format!(
                    "<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{r}\" fill=\"{}\"/>",
                    escape_html(fill)
                ));
            }
            ["rect", x, y, rw, rh, rest @ ..] => {
                let (Ok(x), Ok(y), Ok(rw), Ok(rh)) = (
                    x.parse::<f64>(),
                    y.parse::<f64>(),
                    rw.parse::<f64>(),
                    rh.parse::<f64>(),
                ) else {
                    return Err((n, format!("Invalid rect coordinates on line {n}.")));
                };
                let fill = rest.first().copied().unwrap_or("#1f3042");
                elements.push(format!(
                    "<rect x=\"{x}\" y=\"{y}\" width=\"{rw}\" height=\"{rh}\" fill=\"{}\" stroke=\"#5882ab\"/>",
                    escape_html(fill)
                ));
            }
            ["line", x1, y1, x2, y2, rest @ ..] => {
                let (Ok(x1), Ok(y1), Ok(x2), Ok(y2)) = (
                    x1.parse::<f64>(),
                    y1.parse::<f64>(),
                    x2.parse::<f64>(),
                    y2.parse::<f64>(),
                ) else {
                    return Err((n, format!("Invalid line coordinates on line {n}.")));
                };
                let stroke = rest.first().copied().unwrap_or("#6ea8fe");
                elements.push(format!(
                    "<line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\" stroke=\"{}\" stroke-width=\"2\"/>",
                    escape_html(stroke)
                ));
            }
            ["text", x, y, label, rest @ ..] => {
                let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>()) else {
                    return Err((n, format!("Invalid text coordinates on line {n}.")));
                };
                let fill = rest.first().copied().unwrap_or("#0f172a");
                elements.push(format!(
                    "<text x=\"{x}\" y=\"{y}\" fill=\"{}\" font-size=\"14\">{}</text>",
                    escape_html(fill),
                    escape_html(label)
                ));
            }
            _ => return Ok(None),
        }
    }
    if elements.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 320 200\">{}</svg>",
        elements.join("")
    )))
}

crate::form!(
    Svg,
    FormCard {
        id: "svg",
        senses: Senses::VISUAL,
        renderer: RendererKind::Scene,
        when_to_use: "Render custom vector shapes, geometric proofs, labeled diagrams, and coordinate figures from inline SVG.",
        keywords: &[
            "svg",
            "vector",
            "geometry",
            "triangle",
            "circle",
            "shape",
            "figure",
            "drawing",
            "illustration",
            "proof",
        ],
        syntax_hint: "Inline `<svg viewBox=\"0 0 W H\">...</svg>` (no scripts, event handlers, foreignObject, or external URLs).",
        example: "<svg viewBox=\"0 0 200 120\"><rect x=\"20\" y=\"20\" width=\"160\" height=\"80\" rx=\"8\" fill=\"#1f3042\" stroke=\"#5882ab\" stroke-width=\"2\"/><circle cx=\"100\" cy=\"60\" r=\"24\" fill=\"#38bdf8\"/></svg>",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let trimmed = block.body.trim();
        if trimmed.is_empty() {
            return;
        }

        if !trimmed.contains('<') && trimmed.lines().count() == 1 && looks_like_stage_directive(trimmed) {
            ir.warn(
                1,
                format!("Skipped \"{trimmed}\". Provide inline `<svg viewBox=\"...\">...</svg>` markup."),
            );
            return;
        }

        let candidate_svg = if find_svg_open_tag(trimmed).is_some() {
            ensure_svg_xmlns(trimmed)
        } else if trimmed.contains('<') {
            let trimmed_lower = trimmed.to_ascii_lowercase();
            if trimmed_lower.contains("<!doctype") || trimmed_lower.contains("<!entity") {
                trimmed.to_string()
            } else {
                format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 240 160\">{trimmed}</svg>"
                )
            }
        } else {
            match parse_concise_vector_fallback(block) {
                Ok(Some(svg)) => svg,
                Ok(None) => {
                    ir.error(
                        1,
                        "Expected inline `<svg viewBox=\"...\">...</svg>` markup or concise vector commands (circle, rect, line, text).",
                    );
                    return;
                }
                Err((line, msg)) => {
                    ir.error(line, msg);
                    return;
                }
            }
        };

        match render::eyes::sanitize_and_validate_svg(&candidate_svg) {
            Ok(asset) => {
                let width = if asset.width > 0.0 { asset.width as f32 } else { 240.0 };
                let height = if asset.height > 0.0 { asset.height as f32 } else { 160.0 };
                let label = format!("SVG ({:.0}x{:.0})", width, height);
                ir.push(Op::Svg {
                    id: ir.id("graphic"),
                    label,
                    svg: asset.svg,
                    width,
                    height,
                    place: Place::Auto,
                    at: None,
                });
            }
            Err(err) => {
                ir.error(1, format!("Rejected unsafe or invalid SVG markup: {err}"));
            }
        }
    }
);
