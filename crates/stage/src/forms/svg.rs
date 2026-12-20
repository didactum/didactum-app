//! Safe inline SVG (and concise vector shorthand) form validated by `render::eyes::validate_svg`.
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

/// Strictly rejects dangerous SVG/XML markup: `<script>`, inline `on*=` event handlers,
/// `javascript:` / `vbscript:` / `data:text/html`, `<foreignObject>`, embedded active tags,
/// and external `http://` / `https://` / `//` references in `href`, `xlink:href`, `src`, or `url(...)`.
fn check_svg_safety(src: &str) -> Result<(), (u32, String)> {
    let lower = src.to_ascii_lowercase();
    let line_of = |byte_idx: usize| -> u32 {
        src[..byte_idx.min(src.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count() as u32
            + 1
    };

    // 1. Forbidden elements (including whitespace tricks like `< script`).
    const FORBIDDEN_TAGS: &[&str] = &[
        "script",
        "foreignobject",
        "iframe",
        "object",
        "embed",
        "applet",
        "meta",
        "link",
        "handler",
    ];
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'/') {
                j += 1;
            }
            let start = j;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
            {
                j += 1;
            }
            let tag = &lower[start..j];
            let local = tag.rsplit(':').next().unwrap_or(tag);
            if FORBIDDEN_TAGS.contains(&local) {
                return Err((
                    line_of(i),
                    format!("forbidden <{local}> element in SVG"),
                ));
            }
        }
        i += 1;
    }

    // 2. Inline `on[a-z]+=` event handler attributes.
    let mut k = 0;
    while k + 3 < bytes.len() {
        let prev_boundary = k == 0
            || bytes[k - 1].is_ascii_whitespace()
            || bytes[k - 1] == b'/'
            || bytes[k - 1] == b'<'
            || bytes[k - 1] == b'"'
            || bytes[k - 1] == b'\'';
        if prev_boundary && bytes[k] == b'o' && bytes[k + 1] == b'n' && bytes[k + 2].is_ascii_alphabetic() {
            let mut m = k + 2;
            while m < bytes.len() && bytes[m].is_ascii_alphabetic() {
                m += 1;
            }
            let attr_end = m;
            while m < bytes.len() && bytes[m].is_ascii_whitespace() {
                m += 1;
            }
            if m < bytes.len() && bytes[m] == b'=' {
                let attr = &lower[k..attr_end];
                return Err((
                    line_of(k),
                    format!("forbidden inline event handler `{attr}=` in SVG"),
                ));
            }
        }
        k += 1;
    }

    // 3. Dangerous URI schemes (`javascript:`, `vbscript:`, `data:text/html`) even with whitespace.
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    for scheme in ["javascript:", "vbscript:", "data:text/html"] {
        if compact.contains(scheme) {
            let line = lower.find(scheme).map(line_of).unwrap_or(1);
            return Err((line, format!("forbidden `{scheme}` URI in SVG")));
        }
    }

    // 4. External URLs in `href`, `xlink:href`, `src`, `action`, `formaction`, or CSS `url(...)`.
    // Note: XML namespace declarations (`xmlns="http://www.w3.org/2000/svg"`) are permitted.
    for attr_name in ["xlink:href", "href", "src", "action", "formaction"] {
        let needle = attr_name.as_bytes();
        let mut pos = 0;
        while pos + needle.len() < bytes.len() {
            if &bytes[pos..pos + needle.len()] == needle {
                let prev_ok = pos == 0
                    || bytes[pos - 1].is_ascii_whitespace()
                    || bytes[pos - 1] == b'/';
                if prev_ok {
                    let mut p = pos + needle.len();
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < bytes.len() && bytes[p] == b'=' {
                        p += 1;
                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                            let quote = bytes[p];
                            let vstart = p + 1;
                            let vend = bytes[vstart..]
                                .iter()
                                .position(|&b| b == quote)
                                .map_or(bytes.len(), |r| vstart + r);
                            let val = lower[vstart..vend].trim();
                            if val.starts_with("http://")
                                || val.starts_with("https://")
                                || val.starts_with("//")
                            {
                                return Err((
                                    line_of(pos),
                                    format!("forbidden external URL in `{attr_name}` attribute"),
                                ));
                            }
                        }
                    }
                }
            }
            pos += 1;
        }
    }

    // CSS `url(...)` referencing external URLs.
    let mut u = 0;
    while let Some(rel) = lower[u..].find("url(") {
        let idx = u + rel;
        let rest = lower[idx + 4..].trim_start().trim_start_matches(['"', '\'']).trim_start();
        if rest.starts_with("http://") || rest.starts_with("https://") || rest.starts_with("//") {
            return Err((line_of(idx), "forbidden external URL in CSS url(...)".into()));
        }
        u = idx + 4;
    }

    Ok(())
}

fn strip_xml_prolog(src: &str) -> &str {
    let mut s = src.trim();
    loop {
        if let Some(after) = s.strip_prefix("<?xml") {
            if let Some(end) = after.find("?>") {
                s = after[end + 2..].trim_start();
                continue;
            }
        }
        if s.len() >= 9 && s[..9].eq_ignore_ascii_case("<!doctype") {
            if let Some(end) = s.find('>') {
                s = s[end + 1..].trim_start();
                continue;
            }
        }
        break;
    }
    s
}

fn ensure_svg_xmlns(svg: &str) -> String {
    let clean = strip_xml_prolog(svg);
    let Some(start) = clean.find("<svg") else {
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

        if let Err((line, reason)) = check_svg_safety(trimmed) {
            ir.error(line, format!("Rejected unsafe SVG markup: {reason}."));
            return;
        }

        let candidate_svg = if trimmed.contains("<svg") {
            ensure_svg_xmlns(trimmed)
        } else if trimmed.contains('<') {
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 240 160\">{trimmed}</svg>"
            )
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

        match render::eyes::validate_svg(&candidate_svg) {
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
                ir.error(1, format!("Invalid SVG markup: {err}"));
            }
        }
    }
);
