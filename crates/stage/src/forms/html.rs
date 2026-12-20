//! Safe declarative HTML widget form: lowers safe HTML controls/cards into declarative stage
//! ops (`Op::Handle`, `Op::Put`, `Op::Text`). NEVER stores or emits raw HTML, `<script>`,
//! inline `on*=` handlers, `javascript:`, or `eval`.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Feel, Ir, Op, Place};
use std::collections::BTreeSet;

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

/// Rejects executable HTML/JS constructs BEFORE parsing.
fn check_html_safety(src: &str) -> Result<(), (u32, String)> {
    let lower = src.to_ascii_lowercase();
    let line_of = |byte_idx: usize| -> u32 {
        src[..byte_idx.min(src.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count() as u32
            + 1
    };

    const FORBIDDEN_TAGS: &[&str] = &[
        "script",
        "iframe",
        "object",
        "embed",
        "applet",
        "meta",
        "link",
        "base",
        "foreignobject",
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
                return Err((line_of(i), format!("forbidden <{local}> tag")));
            }
        }
        i += 1;
    }

    // Inline `on[a-z]+=` event handlers.
    let mut k = 0;
    while k + 3 < bytes.len() {
        let prev_boundary = k == 0
            || bytes[k - 1].is_ascii_whitespace()
            || bytes[k - 1] == b'/'
            || bytes[k - 1] == b'<'
            || bytes[k - 1] == b'"'
            || bytes[k - 1] == b'\'';
        if prev_boundary
            && bytes[k] == b'o'
            && bytes[k + 1] == b'n'
            && bytes[k + 2].is_ascii_alphabetic()
        {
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
                return Err((line_of(k), format!("forbidden inline event handler `{attr}=`")));
            }
        }
        k += 1;
    }

    // Dangerous URI schemes and JS execution primitives.
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    for needle in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "eval(",
        "newfunction(",
        "innerhtml",
        "srcdoc=",
    ] {
        if compact.contains(needle) {
            let line = lower.find(needle).map(line_of).unwrap_or(1);
            return Err((line, format!("forbidden `{needle}` construct")));
        }
    }

    Ok(())
}

#[derive(Debug)]
enum Token {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    Close {
        name: String,
    },
    Text(String),
}

fn decode_entities(raw: &str) -> String {
    raw.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn normalize_ws(raw: &str) -> String {
    decode_entities(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_attrs(raw: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let kstart = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = raw[kstart..i].to_ascii_lowercase();
        if key.is_empty() {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let v = decode_entities(&raw[vstart..i]);
                if i < bytes.len() {
                    i += 1;
                }
                v
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                    i += 1;
                }
                decode_entities(&raw[vstart..i])
            }
        } else {
            String::new()
        };
        attrs.push((key, val));
    }
    attrs
}

fn tokenize_html(src: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut rest = src;
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                let txt = normalize_ws(&rest[..lt]);
                if !txt.is_empty() {
                    tokens.push(Token::Text(txt));
                }
            }
            let after_lt = &rest[lt + 1..];
            // Skip HTML comments cleanly.
            if let Some(comment) = after_lt.strip_prefix("!--") {
                if let Some(end) = comment.find("-->") {
                    rest = &comment[end + 3..];
                } else {
                    break;
                }
                continue;
            }
            let Some(gt) = after_lt.find('>') else {
                break;
            };
            let tag_body = after_lt[..gt].trim();
            rest = &after_lt[gt + 1..];

            if tag_body.is_empty() || tag_body.starts_with('!') || tag_body.starts_with('?') {
                continue;
            }
            if let Some(close_rest) = tag_body.strip_prefix('/') {
                let name = close_rest
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !name.is_empty() {
                    tokens.push(Token::Close { name });
                }
            } else {
                let self_closing = tag_body.ends_with('/');
                let clean_body = tag_body.trim_end_matches('/').trim();
                let split_at = clean_body
                    .find(char::is_whitespace)
                    .unwrap_or(clean_body.len());
                let name = clean_body[..split_at].to_ascii_lowercase();
                let attrs = parse_attrs(&clean_body[split_at..]);
                if !name.is_empty() {
                    tokens.push(Token::Open {
                        name,
                        attrs,
                        self_closing,
                    });
                }
            }
        } else {
            let txt = normalize_ws(rest);
            if !txt.is_empty() {
                tokens.push(Token::Text(txt));
            }
            break;
        }
    }
    tokens
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

fn slugify(raw: &str, fallback: &str) -> String {
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !slug.ends_with('_') && !slug.is_empty() {
            slug.push('_');
        }
        if slug.len() >= 20 {
            break;
        }
    }
    let slug = slug.trim_matches('_').to_string();
    if slug.is_empty() {
        fallback.to_string()
    } else {
        slug
    }
}

fn unique_id(used: &mut BTreeSet<String>, candidate: String) -> String {
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for suffix in 2..=999 {
        let next = format!("{candidate}{suffix}");
        if used.insert(next.clone()) {
            return next;
        }
    }
    candidate
}

crate::form!(
    Html,
    FormCard {
        id: "html",
        senses: Senses::VISUAL.and(Senses::INTERACTIVE),
        renderer: RendererKind::Scene,
        when_to_use: "Build safe declarative interactive widgets with sliders, inputs, buttons, and cards for hands-on exploration.",
        keywords: &[
            "html",
            "widget",
            "interactive",
            "slider",
            "input",
            "button",
            "card",
            "form",
            "control",
            "controls",
            "ui",
        ],
        syntax_hint: "Declarative HTML using `<div>`, `<h1..h4>`, `<p>`, `<label>`, `<input type=\"range|number|text|checkbox\">`, `<button>`, `<select>`. Scripts and `on*=` are forbidden.",
        example: "<div><h3>Gain Control</h3><label>Gain <input type=\"range\" min=\"0\" max=\"10\" value=\"5\"/></label><button>Check</button></div>",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let trimmed = block.body.trim();
        if trimmed.is_empty() {
            return;
        }

        if !trimmed.contains('<') && trimmed.lines().count() == 1 && looks_like_stage_directive(trimmed) {
            ir.warn(
                1,
                format!("Skipped \"{trimmed}\". Provide declarative HTML markup (e.g. `<label>Gain <input type=\"range\" min=\"0\" max=\"10\" value=\"5\"/></label>`)."),
            );
            return;
        }

        if let Err((line, reason)) = check_html_safety(trimmed) {
            ir.error(
                line,
                format!(
                    "Rejected unsafe HTML markup: {reason}. Use declarative elements without scripts or inline event handlers."
                ),
            );
            return;
        }

        let tokens = tokenize_html(trimmed);
        let mut used_ids = BTreeSet::new();
        let mut ctrl_count = 0u32;
        let mut btn_count = 0u32;
        let mut txt_count = 0u32;

        let mut in_label = false;
        let mut label_buf = String::new();
        let mut label_consumed_by_control = false;

        let mut in_button = false;
        let mut button_id: Option<String> = None;
        let mut button_buf = String::new();

        let mut in_select = false;
        let mut select_id: Option<String> = None;
        let mut select_label = String::new();
        let mut select_options: Vec<String> = Vec::new();
        let mut in_option = false;

        let mut in_style = false;

        for tok in tokens {
            match tok {
                Token::Open { name, attrs, self_closing } => {
                    if name == "style" {
                        if !self_closing {
                            in_style = true;
                        }
                        continue;
                    }
                    if in_style {
                        continue;
                    }
                    match name.as_str() {
                        "label" => {
                            in_label = true;
                            label_buf.clear();
                            label_consumed_by_control = false;
                        }
                        "button" => {
                            in_button = true;
                            button_buf.clear();
                            button_id = attr(&attrs, "id")
                                .or_else(|| attr(&attrs, "name"))
                                .map(str::to_string);
                            if self_closing {
                                in_button = false;
                            }
                        }
                        "select" => {
                            in_select = true;
                            select_options.clear();
                            select_id = attr(&attrs, "id")
                                .or_else(|| attr(&attrs, "name"))
                                .map(str::to_string);
                            select_label = attr(&attrs, "aria-label")
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    if in_label && !label_buf.is_empty() {
                                        label_consumed_by_control = true;
                                        label_buf.clone()
                                    } else {
                                        "Select".to_string()
                                    }
                                });
                            if self_closing {
                                in_select = false;
                            }
                        }
                        "option" if in_select => {
                            in_option = true;
                        }
                        "input" => {
                            ctrl_count += 1;
                            let input_type = attr(&attrs, "type")
                                .unwrap_or("text")
                                .to_ascii_lowercase();
                            let label = attr(&attrs, "aria-label")
                                .or_else(|| attr(&attrs, "placeholder"))
                                .map(str::to_string)
                                .or_else(|| {
                                    if in_label && !label_buf.is_empty() {
                                        label_consumed_by_control = true;
                                        Some(label_buf.clone())
                                    } else {
                                        None
                                    }
                                })
                                .or_else(|| attr(&attrs, "name").map(str::to_string))
                                .or_else(|| attr(&attrs, "id").map(str::to_string))
                                .unwrap_or_else(|| format!("Input {ctrl_count}"));

                            let base_slug = attr(&attrs, "id")
                                .or_else(|| attr(&attrs, "name"))
                                .map(|s| slugify(s, "ctrl"))
                                .unwrap_or_else(|| slugify(&label, &format!("ctrl{ctrl_count}")));
                            let local_id = unique_id(&mut used_ids, base_slug);

                            if matches!(input_type.as_str(), "range" | "number") {
                                let min = attr(&attrs, "min")
                                    .and_then(|v| v.parse::<f64>().ok())
                                    .filter(|v| v.is_finite())
                                    .unwrap_or(0.0);
                                let raw_max = attr(&attrs, "max")
                                    .and_then(|v| v.parse::<f64>().ok())
                                    .filter(|v| v.is_finite())
                                    .unwrap_or(100.0);
                                let max = if raw_max > min { raw_max } else { min + 10.0 };
                                let value = attr(&attrs, "value")
                                    .and_then(|v| v.parse::<f64>().ok())
                                    .filter(|v| v.is_finite())
                                    .unwrap_or((min + max) * 0.5)
                                    .clamp(min, max);
                                ir.push(Op::Handle {
                                    id: ir.id(&local_id),
                                    param: local_id,
                                    min,
                                    max,
                                    value,
                                    label,
                                    feel: Some(Feel::Detent),
                                    at: None,
                                });
                            } else {
                                let val_hint = attr(&attrs, "value")
                                    .map(|v| format!(": {v}"))
                                    .unwrap_or_default();
                                ir.push(Op::Put {
                                    id: ir.id(&local_id),
                                    label: format!("{label}{val_hint}"),
                                    glyph: String::new(),
                                    place: Place::Auto,
                                    feel: Some(Feel::Snap),
                                    at: None,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                Token::Close { name } => {
                    if name == "style" {
                        in_style = false;
                        continue;
                    }
                    if in_style {
                        continue;
                    }
                    match name.as_str() {
                        "label" => {
                            if in_label && !label_consumed_by_control && !label_buf.is_empty() {
                                txt_count += 1;
                                let local_id =
                                    unique_id(&mut used_ids, format!("txt{txt_count}"));
                                ir.push(Op::Text {
                                    id: ir.id(&local_id),
                                    text: label_buf.clone(),
                                    place: Place::Auto,
                                    at: None,
                                });
                            }
                            in_label = false;
                            label_buf.clear();
                            label_consumed_by_control = false;
                        }
                        "button" if in_button => {
                            btn_count += 1;
                            let text = if button_buf.is_empty() {
                                format!("Button {btn_count}")
                            } else {
                                button_buf.clone()
                            };
                            let base_slug = button_id
                                .take()
                                .map(|s| slugify(&s, "btn"))
                                .unwrap_or_else(|| format!("btn{btn_count}"));
                            let local_id = unique_id(&mut used_ids, base_slug);
                            ir.push(Op::Put {
                                id: ir.id(&local_id),
                                label: text,
                                glyph: String::new(),
                                place: Place::Auto,
                                feel: Some(Feel::Snap),
                                at: None,
                            });
                            in_button = false;
                            button_buf.clear();
                        }
                        "option" => {
                            in_option = false;
                        }
                        "select" if in_select => {
                            ctrl_count += 1;
                            let base_slug = select_id
                                .take()
                                .map(|s| slugify(&s, "select"))
                                .unwrap_or_else(|| format!("select{ctrl_count}"));
                            let local_id = unique_id(&mut used_ids, base_slug);
                            let opts = if select_options.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", select_options.join(" | "))
                            };
                            ir.push(Op::Put {
                                id: ir.id(&local_id),
                                label: format!("{select_label}{opts}"),
                                glyph: String::new(),
                                place: Place::Auto,
                                feel: Some(Feel::Detent),
                                at: None,
                            });
                            in_select = false;
                            select_options.clear();
                        }
                        _ => {}
                    }
                }
                Token::Text(txt) => {
                    if in_style || txt.is_empty() {
                        continue;
                    }
                    if in_button {
                        if !button_buf.is_empty() {
                            button_buf.push(' ');
                        }
                        button_buf.push_str(&txt);
                    } else if in_option {
                        select_options.push(txt);
                    } else if in_label {
                        if !label_buf.is_empty() {
                            label_buf.push(' ');
                        }
                        label_buf.push_str(&txt);
                    } else {
                        txt_count += 1;
                        let local_id = unique_id(&mut used_ids, format!("txt{txt_count}"));
                        ir.push(Op::Text {
                            id: ir.id(&local_id),
                            text: txt,
                            place: Place::Auto,
                            at: None,
                        });
                    }
                }
            }
        }

        // Flush any unclosed button/label gracefully without panicking.
        if in_button && !button_buf.is_empty() {
            btn_count += 1;
            let local_id = unique_id(&mut used_ids, format!("btn{btn_count}"));
            ir.push(Op::Put {
                id: ir.id(&local_id),
                label: button_buf,
                glyph: String::new(),
                place: Place::Auto,
                feel: Some(Feel::Snap),
                at: None,
            });
        }
        if in_label && !label_consumed_by_control && !label_buf.is_empty() {
            txt_count += 1;
            let local_id = unique_id(&mut used_ids, format!("txt{txt_count}"));
            ir.push(Op::Text {
                id: ir.id(&local_id),
                text: label_buf,
                place: Place::Auto,
                at: None,
            });
        }

        if ir.ops.is_empty() {
            ir.error(
                1,
                "HTML block produced no visible controls or text elements.",
            );
        }
    }
);
