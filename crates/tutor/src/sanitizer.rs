use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use protocol::validation::slugify;

use protocol::escape::escape_script_json;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SanitizeReport {
    pub html: String,
    pub stripped_external_scripts: usize,
    pub stripped_external_links: usize,
    pub stripped_external_imports: usize,
    pub stripped_iframes: usize,
    pub wrapped_fragment: bool,
    pub warnings: Vec<String>,
    /// Study Kit markup that cannot render and could not be repaired. The caller must refuse to
    /// save the HTML and hand these back to the model, each with its exact fix.
    #[serde(default)]
    pub errors: Vec<String>,
}

impl SanitizeReport {
    pub fn total_stripped(&self) -> usize {
        self.stripped_external_scripts
            + self.stripped_external_links
            + self.stripped_external_imports
            + self.stripped_iframes
    }
}

/// Sanitize interactive explainer HTML so it is guaranteed 100% offline-safe:
/// - Strips external `<script src="http...">` and `<script src="//...">`
/// - Strips external `<link href="http...">` and `<link href="//...">`
/// - Strips external CSS `@import url(http...)` / `@import "http..."` inside `<style>`
/// - Strips all `<iframe>` tags
/// - Preserves inline `<script>`, `<style>`, `<svg>`, `<canvas>`, and Didactum Study Kit elements
///   (`<didactum-quiz>`, `<didactum-flashcards>`, `<didactum-stepper>`, `<didactum-plot>`,
///   `<didactum-deck>` with its `<didactum-slide>`s)
/// - Wraps HTML fragments in a valid `<!doctype html>` document
pub fn sanitize_explainer_html(html: &str) -> SanitizeReport {
    let mut report = SanitizeReport {
        html: String::with_capacity(html.len() + 128),
        stripped_external_scripts: 0,
        stripped_external_links: 0,
        stripped_external_imports: 0,
        stripped_iframes: 0,
        wrapped_fragment: false,
        warnings: Vec::new(),
        errors: Vec::new(),
    };

    let html = strip_markdown_fences(html);
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(html.len() + 128);
    let mut doctypes_dropped = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map(|off| i + off).unwrap_or(len);
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }

        // Preserve HTML comments verbatim.
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .map(|off| i + 4 + off + 3)
                .unwrap_or(len);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }

        // Preserve declarations / CDATA / processing instructions verbatim, except doctypes:
        // models repeat them, and exactly one is put back below.
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            let end = find_tag_end(html, i);
            if is_doctype_ci(&html[i..end]) {
                doctypes_dropped += 1;
            } else {
                out.push_str(&html[i..end]);
            }
            i = end;
            continue;
        }

        // Parse opening or closing tag bounds.
        let tag_end = find_tag_end(html, i);
        let tag_slice = &html[i..tag_end];

        if let Some((tag_name, attrs_str, self_closing)) = parse_start_tag(tag_slice) {
            if tag_name.eq_ignore_ascii_case("script") {
                let raw_end = if self_closing {
                    tag_end
                } else {
                    find_closing_raw_tag(html, tag_end, "script")
                };

                let is_external = find_attr_value(attrs_str, "src")
                    .as_deref()
                    .is_some_and(is_external_url);

                if is_external {
                    report.stripped_external_scripts += 1;
                    report
                        .warnings
                        .push("stripped external <script> tag".to_string());
                } else {
                    out.push_str(&html[i..raw_end]);
                }
                i = raw_end;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("style") {
                if self_closing {
                    out.push_str(tag_slice);
                    i = tag_end;
                    continue;
                }
                let (content_end, raw_end) = find_closing_raw_tag_split(html, tag_end, "style");
                out.push_str(tag_slice);
                let (cleaned_css, stripped) = strip_external_css_imports(&html[tag_end..content_end]);
                if stripped > 0 {
                    report.stripped_external_imports += stripped;
                    report.warnings.push(format!(
                        "stripped {stripped} external CSS @import rule(s)"
                    ));
                }
                out.push_str(&cleaned_css);
                out.push_str(&html[content_end..raw_end]);
                i = raw_end;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("link") {
                let is_external = find_attr_value(attrs_str, "href")
                    .as_deref()
                    .is_some_and(is_external_url);
                if is_external {
                    report.stripped_external_links += 1;
                    report
                        .warnings
                        .push("stripped external <link> tag".to_string());
                } else {
                    out.push_str(tag_slice);
                }
                i = tag_end;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("base") || tag_name.eq_ignore_ascii_case("embed") {
                if tag_name.eq_ignore_ascii_case("base") {
                    report.stripped_external_links += 1;
                } else {
                    report.stripped_iframes += 1;
                }
                report.warnings.push(format!("stripped <{}> tag", tag_name.to_ascii_lowercase()));
                i = tag_end;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("object") {
                report.stripped_iframes += 1;
                report.warnings.push("stripped <object> tag".to_string());
                i = if self_closing {
                    tag_end
                } else {
                    find_closing_raw_tag_optional(html, tag_end, "object").unwrap_or(tag_end)
                };
                continue;
            }

            if tag_name.eq_ignore_ascii_case("meta")
                && find_attr_value(attrs_str, "http-equiv")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"))
            {
                report.stripped_external_links += 1;
                report.warnings.push("stripped <meta http-equiv=refresh> tag".to_string());
                i = tag_end;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("iframe") {
                let raw_end = if self_closing {
                    tag_end
                } else {
                    find_closing_raw_tag_optional(html, tag_end, "iframe").unwrap_or(tag_end)
                };
                report.stripped_iframes += 1;
                report.warnings.push("stripped <iframe> tag".to_string());
                i = raw_end;
                continue;
            }
        } else if is_closing_tag_named(tag_slice, "iframe")
            || is_closing_tag_named(tag_slice, "object")
            || is_closing_tag_named(tag_slice, "base")
            || is_closing_tag_named(tag_slice, "embed")
        {
            // Drop any stray closing </iframe> tag.
            i = tag_end;
            continue;
        }

        out.push_str(tag_slice);
        i = tag_end;
    }

    if doctypes_dropped > 1 {
        report.warnings.push(format!(
            "collapsed {doctypes_dropped} <!doctype> declarations into one"
        ));
    }

    let trimmed = out.trim();
    let document = if contains_start_tag_ci(trimmed, "html") {
        format!("<!doctype html>\n{trimmed}")
    } else {
        report.wrapped_fragment = true;
        wrap_html_fragment(trimmed)
    };

    let kit = normalize_and_validate_study_kit(&document);
    report.html = kit.html.trim().to_string();
    report.warnings.extend(kit.warnings);
    report.errors = kit.errors;
    report
}

/// An LLM often wraps its whole answer in a markdown fence (optionally after a line of prose).
/// Fences inside real markup (a `<pre>` sample) are left alone: the text before the first fence
/// must contain no tags.
fn strip_markdown_fences(html: &str) -> &str {
    let trimmed = html.trim();
    let Some(open) = trimmed.find("```") else {
        return trimmed;
    };
    if trimmed[..open].contains('<') {
        return trimmed;
    }
    let after_open = &trimmed[open + 3..];
    let body_start = after_open.find('\n').map_or(after_open.len(), |nl| nl + 1);
    let body = &after_open[body_start..];
    let body = match body.rfind("```") {
        Some(close) => &body[..close],
        None => body,
    };
    body.trim()
}

fn find_tag_end(html: &str, start: usize) -> usize {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;

    while i < len {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return i + 1;
        }
        i += 1;
    }
    len
}

fn parse_start_tag(tag: &str) -> Option<(&str, &str, bool)> {
    let inner = tag.strip_prefix('<')?.strip_suffix('>')?;
    let bytes = inner.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }

    let mut end = 0usize;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b':'))
    {
        end += 1;
    }
    let name = &inner[..end];
    let rest = &inner[end..];
    let trimmed_rest = rest.trim_end();
    let (attrs, self_closing) = if let Some(stripped) = trimmed_rest.strip_suffix('/') {
        (stripped, true)
    } else {
        (trimmed_rest, false)
    };
    Some((name, attrs, self_closing))
}

fn is_closing_tag_named(tag: &str, target: &str) -> bool {
    let Some(inner) = tag.strip_prefix("</").and_then(|s| s.strip_suffix('>')) else {
        return false;
    };
    inner.trim().eq_ignore_ascii_case(target)
}

fn find_attr_value(attrs: &str, target_name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                ""
            } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let v = &attrs[val_start..i];
                if i < len && bytes[i] == q {
                    i += 1;
                }
                v
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[val_start..i]
            }
        } else {
            ""
        };

        if name.eq_ignore_ascii_case(target_name) {
            return Some(value.to_string());
        }
    }
    None
}

/// A URL as the browser will read it: entities decoded, the blanks it ignores removed, lowercased.
fn normalize_url(raw: &str) -> String {
    let named = ["&colon;", "&sol;", "&tab;", "&newline;"]
        .iter()
        .zip([":", "/", "", ""])
        .fold(raw.to_string(), |acc, (from, to)| {
            let mut out = String::with_capacity(acc.len());
            let mut rest = acc.as_str();
            while let Some(at) = rest.to_ascii_lowercase().find(from) {
                out.push_str(&rest[..at]);
                out.push_str(to);
                rest = &rest[at + from.len()..];
            }
            out.push_str(rest);
            out
        });
    decode_numeric_refs(&decode_entities(&named))
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// True for anything that is not a same-origin path: protocol-relative or any scheme except an
/// inline `data:` / `blob:` payload.
fn is_external_url(raw: &str) -> bool {
    let url = normalize_url(raw);
    if url.starts_with("//") {
        return true;
    }
    let scheme = url.split(['/', '#', '?']).next().unwrap_or("");
    scheme.contains(':') && !url.starts_with("data:") && !url.starts_with("blob:")
}

fn find_closing_raw_tag(html: &str, from: usize, tag_name: &str) -> usize {
    find_closing_raw_tag_split(html, from, tag_name).1
}

fn find_closing_raw_tag_split(html: &str, from: usize, tag_name: &str) -> (usize, usize) {
    match find_closing_raw_tag_positions(html, from, tag_name) {
        Some(pos) => pos,
        None => (html.len(), html.len()),
    }
}

fn find_closing_raw_tag_optional(html: &str, from: usize, tag_name: &str) -> Option<usize> {
    find_closing_raw_tag_positions(html, from, tag_name).map(|(_, end)| end)
}

fn find_closing_raw_tag_positions(
    html: &str,
    from: usize,
    tag_name: &str,
) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tlen = tag_name.len();
    let mut i = from;

    while i + 2 + tlen <= len {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tlen].eq_ignore_ascii_case(tag_name.as_bytes())
        {
            let after = i + 2 + tlen;
            if after < len
                && (bytes[after] == b'>'
                    || bytes[after].is_ascii_whitespace()
                    || bytes[after] == b'/')
            {
                let close_end = html[after..]
                    .find('>')
                    .map(|off| after + off + 1)
                    .unwrap_or(len);
                return Some((i, close_end));
            }
        }
        i += 1;
    }
    None
}

fn strip_external_css_imports(css: &str) -> (String, usize) {
    let mut out = String::with_capacity(css.len());
    let mut stripped = 0usize;
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Skip CSS comments verbatim.
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let end = css[i + 2..]
                .find("*/")
                .map(|off| i + 2 + off + 2)
                .unwrap_or(len);
            out.push_str(&css[i..end]);
            i = end;
            continue;
        }

        if bytes[i] == b'@'
            && i + 7 <= len
            && bytes[i..i + 7].eq_ignore_ascii_case(b"@import")
            && (i + 7 == len
                || bytes[i + 7].is_ascii_whitespace()
                || matches!(bytes[i + 7], b'"' | b'\'' | b'('))
        {
            let stmt_end = find_css_statement_end(css, i);
            let stmt = &css[i..stmt_end];
            if css_import_is_external(stmt) {
                stripped += 1;
                i = stmt_end;
                continue;
            }
            out.push_str(stmt);
            i = stmt_end;
            continue;
        }

        let ch_len = css[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&css[i..i + ch_len]);
        i += ch_len;
    }

    (out, stripped)
}

fn find_css_statement_end(css: &str, start: usize) -> usize {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut escaped = false;

    while i < len {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b';' {
            return i + 1;
        } else if b == b'\n' && css[start..i].contains(')') {
            return i;
        }
        i += 1;
    }
    len
}

fn css_import_is_external(stmt: &str) -> bool {
    let rest = stmt[7..].trim_start();
    let url_candidate = if rest.as_bytes().get(..3).is_some_and(|b| b.eq_ignore_ascii_case(b"url"))
        && rest.len() >= 4
    {
        let after_url = rest[3..].trim_start();
        if let Some(inside) = after_url.strip_prefix('(') {
            let inside = inside.trim_start();
            if let Some(inner) = inside.strip_prefix('"') {
                inner.split('"').next().unwrap_or("")
            } else if let Some(inner) = inside.strip_prefix('\'') {
                inner.split('\'').next().unwrap_or("")
            } else {
                inside.split(')').next().unwrap_or("").trim()
            }
        } else {
            ""
        }
    } else if let Some(inner) = rest.strip_prefix('"') {
        inner.split('"').next().unwrap_or("")
    } else if let Some(inner) = rest.strip_prefix('\'') {
        inner.split('\'').next().unwrap_or("")
    } else {
        ""
    };

    is_external_url(url_candidate)
}

fn contains_start_tag_ci(html: &str, target: &str) -> bool {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tlen = target.len();
    let mut i = 0usize;

    while i + 1 + tlen < len {
        if bytes[i] == b'<' && bytes[i + 1..i + 1 + tlen].eq_ignore_ascii_case(target.as_bytes()) {
            let next = bytes[i + 1 + tlen];
            if next == b'>' || next.is_ascii_whitespace() || next == b'/' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// `<!doctype ...>` in any case. Byte-wise, so multibyte text never lands on a char boundary.
fn is_doctype_ci(declaration: &str) -> bool {
    declaration
        .as_bytes()
        .get(..9)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"<!doctype"))
}

fn wrap_html_fragment(fragment: &str) -> String {
    format!(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>Didactum Explainer</title>\n</head>\n<body>\n{fragment}\n</body>\n</html>\n"
    )
}

// ---------------------------------------------------------------------------------------------
// Study Kit normalizer + validator
// ---------------------------------------------------------------------------------------------

/// Result of [`normalize_and_validate_study_kit`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StudyKitValidation {
    /// The HTML with every Study Kit element rewritten into the one canonical shape.
    pub html: String,
    /// What was repaired (informational; the model may learn from it).
    pub warnings: Vec<String>,
    /// What cannot render and could not be repaired; each carries the exact fix.
    pub errors: Vec<String>,
}

const QUIZ_FIX: &str = "Fix: <didactum-quiz><script type=\"application/json\">[{\"q\":\"Question?\",\"options\":[\"A\",\"B\",\"C\"],\"answer\":0,\"explanation\":\"Why.\",\"concept\":\"Topic\"}]</script></didactum-quiz> where \"answer\" is the 0-based index of the correct option.";
const CARDS_FIX: &str = "Fix: <didactum-flashcards><script type=\"application/json\">[{\"front\":\"Prompt\",\"back\":\"Answer\",\"hint\":\"Optional nudge\"}]</script></didactum-flashcards>.";
const STEPPER_FIX: &str = "Fix: <didactum-stepper><section data-title=\"Step 1\">...</section><section data-title=\"Step 2\">...</section></didactum-stepper>.";
const PLOT_FIX: &str = "Fix: <didactum-plot data-fn=\"a*sin(x)\" data-params='{\"a\":{\"min\":0,\"max\":5,\"value\":1}}' data-xmin=\"-6\" data-xmax=\"6\"></didactum-plot> using only x, parameters, numbers, + - * / ^ ( ) and sin cos tan sqrt abs log ln exp floor ceil round min max.";

const KIT_ELEMENTS: [&str; 4] = [
    "didactum-quiz",
    "didactum-flashcards",
    "didactum-stepper",
    "didactum-plot",
];

/// Rewrites every Study Kit element (`<didactum-quiz>`, `-flashcards`, `-stepper`, `-plot`) into
/// the canonical shape the offline kit renders, and reports what could not be repaired.
///
/// Idempotent: normalizing canonical output returns it unchanged.
pub fn normalize_and_validate_study_kit(html: &str) -> StudyKitValidation {
    let mut result = StudyKitValidation::default();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(html.len() + 256);
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map_or(len, |off| i + off);
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map_or(len, |off| i + 4 + off + 3);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            let end = find_tag_end(html, i);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }

        let tag_end = find_tag_end(html, i);
        let tag_slice = &html[i..tag_end];
        if let Some((name, attrs_str, self_closing)) = parse_start_tag(tag_slice) {
            let lower = name.to_ascii_lowercase();
            if lower == "script" || lower == "style" {
                let raw_end = if self_closing {
                    tag_end
                } else {
                    find_closing_raw_tag(html, tag_end, &lower)
                };
                out.push_str(&html[i..raw_end]);
                i = raw_end;
                continue;
            }
            if KIT_ELEMENTS.contains(&lower.as_str()) || lower == DECK {
                let (inner, element_end) = if self_closing {
                    ("", tag_end)
                } else {
                    match find_closing_raw_tag_positions(html, tag_end, &lower) {
                        Some((content_end, close_end)) => (&html[tag_end..content_end], close_end),
                        None => {
                            result.errors.push(format!(
                                "<{lower}> is never closed. Add </{lower}> after its content."
                            ));
                            out.push_str(tag_slice);
                            i = tag_end;
                            continue;
                        }
                    }
                };
                let attrs = parse_attrs(attrs_str);
                let mut notes = Vec::new();
                if lower == DECK {
                    out.push_str(&rewrite_deck(attrs, inner, &mut notes, &mut result.errors));
                    result.warnings.extend(notes);
                    i = element_end;
                    continue;
                }
                match rewrite_kit_element(&lower, attrs, inner, &mut notes) {
                    Ok(element) => out.push_str(&element),
                    Err(message) => {
                        result.errors.push(message);
                        out.push_str(&html[i..element_end]);
                    }
                }
                result.warnings.extend(notes);
                i = element_end;
                continue;
            }
        }
        out.push_str(tag_slice);
        i = tag_end;
    }

    result.html = out;
    result
}

#[derive(Debug, Clone)]
struct Attr {
    name: String,
    value: Option<String>,
}

fn parse_attrs(attrs: &str) -> Vec<Attr> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = attrs[name_start..i].to_string();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                Some(String::new())
            } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let v = attrs[start..i].to_string();
                if i < len {
                    i += 1;
                }
                Some(v)
            } else {
                let start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                Some(attrs[start..i].to_string())
            }
        } else {
            None
        };
        if !name.is_empty() {
            out.push(Attr { name, value });
        }
    }
    out
}

fn emit_attrs(attrs: &[Attr]) -> String {
    let mut out = String::new();
    for attr in attrs {
        out.push(' ');
        out.push_str(&attr.name);
        if let Some(value) = &attr.value {
            // Single quotes keep JSON readable; a value holding both kinds gets `&quot;`.
            if value.contains('"') && !value.contains('\'') {
                out.push_str(&format!("='{value}'"));
            } else {
                out.push_str(&format!("=\"{}\"", value.replace('"', "&quot;")));
            }
        }
    }
    out
}

fn attr_value<'a>(attrs: &'a [Attr], names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|wanted| {
        attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(wanted))
            .and_then(|a| a.value.as_deref())
    })
}

fn decode_entities(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Visible text of an HTML fragment: tags dropped, entities decoded, whitespace collapsed.
fn inner_text(fragment: &str) -> String {
    let mut text = String::with_capacity(fragment.len());
    let bytes = fragment.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            i = find_tag_end(fragment, i);
            text.push(' ');
        } else {
            let next = fragment[i..].find('<').map_or(bytes.len(), |off| i + off);
            text.push_str(&fragment[i..next]);
            i = next;
        }
    }
    decode_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

struct Block<'a> {
    name: String,
    attrs: Vec<Attr>,
    inner: &'a str,
}

/// The `names` elements of `html` (not nested), plus the text left once they are removed.
fn extract_blocks<'a>(html: &'a str, names: &[&str]) -> (Vec<Block<'a>>, String) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut blocks = Vec::new();
    let mut rest = String::new();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map_or(len, |off| i + off);
            rest.push_str(&html[i..next]);
            i = next;
            continue;
        }
        let tag_end = find_tag_end(html, i);
        let tag = &html[i..tag_end];
        if let Some((name, attrs, self_closing)) = parse_start_tag(tag) {
            let lower = name.to_ascii_lowercase();
            if names.contains(&lower.as_str()) {
                let (inner, end) = if self_closing {
                    ("", tag_end)
                } else if let Some((content_end, close_end)) =
                    find_closing_raw_tag_positions(html, tag_end, &lower)
                {
                    (&html[tag_end..content_end], close_end)
                } else {
                    // Unclosed (`<choice>A<choice>B`): the text up to the next tag.
                    let stop = html[tag_end..].find('<').map_or(len, |off| tag_end + off);
                    (&html[tag_end..stop], stop)
                };
                blocks.push(Block {
                    name: lower,
                    attrs: parse_attrs(attrs),
                    inner,
                });
                i = end;
                continue;
            }
        }
        rest.push_str(tag);
        i = tag_end;
    }
    (blocks, rest)
}

/// Models sometimes leave trailing commas; removes them outside strings.
fn repair_json(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for (idx, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == ',' {
            let next = chars[idx + 1..].iter().find(|n| !n.is_whitespace());
            if matches!(next, Some(']' | '}')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn parse_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(raw.trim())
        .or_else(|_| serde_json::from_str::<Value>(&repair_json(raw.trim())))
        .map_err(|e| e.to_string())
}

/// The JSON a kit element carries: `data-<attr>` or its first `<script type="application/json">`.
fn json_source(attrs: &[Attr], attr_names: &[&str], inner: &str) -> Option<String> {
    if let Some(value) = attr_value(attrs, attr_names) {
        if !value.trim().is_empty() {
            return Some(decode_entities(value));
        }
    }
    let (scripts, _) = extract_blocks(inner, &["script"]);
    scripts
        .into_iter()
        .find(|b| {
            attr_value(&b.attrs, &["type"]).is_some_and(|t| t.to_ascii_lowercase().contains("json"))
        })
        .map(|b| b.inner.to_string())
        .filter(|raw| !raw.trim().is_empty())
}

/// A bare array, or an object wrapping one under one of `keys` (`{"questions":[...]}`).
fn unwrap_items(
    value: Value,
    keys: &[&str],
    element: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(items) => Ok(items),
        Value::Object(map) => {
            for key in keys {
                if let Some(Value::Array(items)) = map.get(*key) {
                    notes.push(format!("{element}: unwrapped {{\"{key}\":[...]}} into a bare JSON array"));
                    return Ok(items.clone());
                }
            }
            if let Some(Value::Array(items)) = map.values().find(|v| v.is_array()) {
                notes.push(format!("{element}: unwrapped a wrapper object into a bare JSON array"));
                return Ok(items.clone());
            }
            Ok(vec![Value::Object(map)])
        }
        _ => Err("expected a JSON array".to_string()),
    }
}

fn first_text(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match obj.get(*k)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn option_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(map) => first_text(map, &["text", "label", "value", "option", "content", "choice"]),
        _ => None,
    }
}

fn resolve_answer(raw: &Value, options: &[String]) -> Option<usize> {
    match raw {
        Value::Number(n) => n.as_u64().map(|v| v as usize).or_else(|| {
            n.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as usize)
        }),
        Value::String(s) => {
            let wanted = s.trim();
            if let Some(idx) = options.iter().position(|o| o.eq_ignore_ascii_case(wanted)) {
                return Some(idx);
            }
            if !wanted.is_empty() && wanted.bytes().all(|b| b.is_ascii_digit()) {
                return wanted.parse().ok();
            }
            let mut chars = wanted.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => {
                    Some((c.to_ascii_uppercase() as u8 - b'A') as usize)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn canon_question(item: &Value, number: usize) -> Result<Value, String> {
    let fail = |problem: &str| format!("<didactum-quiz> question {number} {problem}. {QUIZ_FIX}");
    let Some(obj) = item.as_object() else {
        return Err(fail("is not an object"));
    };
    let q = first_text(obj, &["q", "prompt", "question", "text"])
        .ok_or_else(|| fail("has no question text (\"q\")"))?;
    let raw_options = ["options", "choices", "answers"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_array))
        .ok_or_else(|| fail("has no \"options\" array"))?;
    let mut options = Vec::new();
    let mut flagged = None;
    for raw in raw_options {
        let Some(text) = option_text(raw).filter(|t| !t.is_empty()) else {
            continue;
        };
        if raw.get("correct").or_else(|| raw.get("isCorrect")).and_then(Value::as_bool) == Some(true) {
            flagged = Some(options.len());
        }
        options.push(text);
    }
    if options.len() < 2 {
        return Err(fail("needs at least 2 options"));
    }
    let answer = ["answer", "correctIndex", "correct_index", "correct", "correctAnswer", "correct_answer", "answerIndex"]
        .iter()
        .find_map(|k| obj.get(*k))
        .and_then(|raw| resolve_answer(raw, &options))
        .or(flagged)
        .ok_or_else(|| fail("has no \"answer\" matching one of its options"))?;
    if answer >= options.len() {
        return Err(fail(&format!(
            "has answer {answer} but only {} options (answer is 0-based)",
            options.len()
        )));
    }
    Ok(json!({
        "q": q,
        "options": options,
        "answer": answer,
        "explanation": first_text(obj, &["explanation", "rationale", "why"]).unwrap_or_default(),
        "concept": first_text(obj, &["concept", "topic", "tag"]).unwrap_or_default(),
    }))
}

fn inline_questions(inner: &str) -> Vec<Value> {
    let (questions, _) = extract_blocks(inner, &["question"]);
    questions
        .into_iter()
        .map(|question| {
            let (parts, loose) = extract_blocks(
                question.inner,
                &["choice", "option", "li", "explanation", "prompt", "p", "q"],
            );
            let mut options = Vec::new();
            let mut flagged = None;
            let mut explanation = None;
            let mut prompt = None;
            for part in &parts {
                let text = inner_text(part.inner);
                match part.name.as_str() {
                    "choice" | "option" | "li" => {
                        let marked = ["correct", "data-correct"]
                            .iter()
                            .any(|n| part.attrs.iter().any(|a| a.name.eq_ignore_ascii_case(n)));
                        if marked {
                            flagged = Some(options.len());
                        }
                        options.push(text);
                    }
                    "explanation" => explanation = Some(text),
                    _ => prompt = prompt.or(Some(text)),
                }
            }
            let attrs = &question.attrs;
            let answer = match (attr_value(attrs, &["data-answer", "answer", "correct"]), flagged) {
                (Some(value), _) => Value::String(decode_entities(value)),
                (None, Some(idx)) => json!(idx),
                (None, None) => Value::Null,
            };
            json!({
                "q": attr_value(attrs, &["data-q", "prompt", "q"]).map(decode_entities)
                    .or(prompt)
                    .unwrap_or_else(|| inner_text(&loose)),
                "options": options,
                "answer": answer,
                "explanation": attr_value(attrs, &["data-explanation", "explanation"]).map(decode_entities)
                    .or(explanation).unwrap_or_default(),
                "concept": attr_value(attrs, &["data-concept", "concept"]).map(decode_entities).unwrap_or_default(),
            })
        })
        .collect()
}

fn canon_card(item: &Value, number: usize) -> Result<Value, String> {
    let fail = |problem: &str| format!("<didactum-flashcards> card {number} {problem}. {CARDS_FIX}");
    let Some(obj) = item.as_object() else {
        return Err(fail("is not an object"));
    };
    let front = first_text(obj, &["front", "question", "term", "q", "prompt"])
        .ok_or_else(|| fail("has no \"front\""))?;
    let back = first_text(obj, &["back", "answer", "definition", "a", "explanation"])
        .ok_or_else(|| fail("has no \"back\""))?;
    let mut card = json!({ "front": front, "back": back });
    if let Some(hint) = first_text(obj, &["hint"]) {
        card["hint"] = Value::String(hint);
    }
    Ok(card)
}

fn inline_cards(inner: &str) -> Vec<Value> {
    let (cards, _) = extract_blocks(inner, &["card"]);
    cards
        .into_iter()
        .map(|card| {
            let (parts, _) = extract_blocks(card.inner, &["front", "back", "hint"]);
            let part = |name: &str, attr: &str| {
                parts
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| inner_text(p.inner))
                    .or_else(|| attr_value(&card.attrs, &[attr]).map(decode_entities))
                    .unwrap_or_default()
            };
            json!({
                "front": part("front", "front"),
                "back": part("back", "back"),
                "hint": part("hint", "hint"),
            })
        })
        .collect()
}

fn json_script(items: Vec<Value>) -> String {
    let raw = serde_json::to_string(&Value::Array(items)).unwrap_or_else(|_| "[]".to_string());
    format!(
        "\n<script type=\"application/json\">{}</script>\n",
        escape_script_json(&raw)
    )
}

fn without(attrs: Vec<Attr>, names: &[&str]) -> Vec<Attr> {
    attrs
        .into_iter()
        .filter(|a| !names.iter().any(|n| a.name.eq_ignore_ascii_case(n)))
        .collect()
}

fn rewrite_kit_element(
    tag: &str,
    attrs: Vec<Attr>,
    inner: &str,
    notes: &mut Vec<String>,
) -> Result<String, String> {
    match tag {
        "didactum-quiz" => {
            let raw = json_source(&attrs, &["data-questions", "questions"], inner);
            let items = match raw {
                Some(raw) => {
                    let value = parse_json(&raw).map_err(|e| {
                        format!("<didactum-quiz> JSON is unparseable ({e}). {QUIZ_FIX}")
                    })?;
                    unwrap_items(value, &["questions", "items", "quiz"], tag, notes)
                        .map_err(|e| format!("<didactum-quiz> {e}. {QUIZ_FIX}"))?
                }
                None => {
                    let items = inline_questions(inner);
                    if !items.is_empty() {
                        notes.push("didactum-quiz: converted inline <question>/<choice> markup to a JSON array".to_string());
                    }
                    items
                }
            };
            if items.is_empty() {
                return Err(format!("<didactum-quiz> has no questions. {QUIZ_FIX}"));
            }
            let canon = items
                .iter()
                .enumerate()
                .map(|(n, item)| canon_question(item, n + 1))
                .collect::<Result<Vec<_>, _>>()?;
            let attrs = without(attrs, &["data-questions", "questions"]);
            Ok(format!("<{tag}{}>{}</{tag}>", emit_attrs(&attrs), json_script(canon)))
        }
        "didactum-flashcards" => {
            let raw = json_source(&attrs, &["data-cards", "cards"], inner);
            let items = match raw {
                Some(raw) => {
                    let value = parse_json(&raw).map_err(|e| {
                        format!("<didactum-flashcards> JSON is unparseable ({e}). {CARDS_FIX}")
                    })?;
                    unwrap_items(value, &["cards", "flashcards", "items"], tag, notes)
                        .map_err(|e| format!("<didactum-flashcards> {e}. {CARDS_FIX}"))?
                }
                None => {
                    let items = inline_cards(inner);
                    if !items.is_empty() {
                        notes.push("didactum-flashcards: converted inline <card> markup to a JSON array".to_string());
                    }
                    items
                }
            };
            if items.is_empty() {
                return Err(format!("<didactum-flashcards> has no cards. {CARDS_FIX}"));
            }
            let canon = items
                .iter()
                .enumerate()
                .map(|(n, item)| canon_card(item, n + 1))
                .collect::<Result<Vec<_>, _>>()?;
            let attrs = without(attrs, &["data-cards", "cards"]);
            Ok(format!("<{tag}{}>{}</{tag}>", emit_attrs(&attrs), json_script(canon)))
        }
        "didactum-stepper" => rewrite_stepper(attrs, inner, notes),
        _ => rewrite_plot(attrs, inner, notes),
    }
}

fn rewrite_stepper(attrs: Vec<Attr>, inner: &str, notes: &mut Vec<String>) -> Result<String, String> {
    let bytes = inner.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(inner.len() + 32);
    let mut steps = 0usize;
    let mut converted = false;
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            let next = inner[i..].find('<').map_or(len, |off| i + off);
            out.push_str(&inner[i..next]);
            i = next;
            continue;
        }
        let tag_end = find_tag_end(inner, i);
        let tag = &inner[i..tag_end];
        if is_closing_tag_named(tag, "step") {
            out.push_str("</section>");
            i = tag_end;
            continue;
        }
        if let Some((name, attrs_str, self_closing)) = parse_start_tag(tag) {
            let lower = name.to_ascii_lowercase();
            match lower.as_str() {
                "script" => {
                    let (content_end, raw_end) = if self_closing {
                        (tag_end, tag_end)
                    } else {
                        find_closing_raw_tag_split(inner, tag_end, "script")
                    };
                    let element = &inner[i..raw_end];
                    let body = &inner[tag_end..content_end];
                    let is_json = attr_value(&parse_attrs(attrs_str), &["type"])
                        .is_some_and(|t| t.to_ascii_lowercase().contains("json"));
                    if is_json {
                        match parse_json(body) {
                            Ok(Value::Array(items)) => steps += items.len(),
                            Ok(Value::Object(map)) => {
                                steps += map.values().filter_map(Value::as_array).map(Vec::len).sum::<usize>();
                            }
                            _ => {
                                return Err(format!(
                                    "<didactum-stepper> JSON script is unparseable. {STEPPER_FIX}"
                                ))
                            }
                        }
                    }
                    out.push_str(element);
                    i = raw_end;
                    continue;
                }
                "step" => {
                    let step_attrs = parse_attrs(attrs_str);
                    let title = attr_value(&step_attrs, &["title", "data-title"]).unwrap_or("").to_string();
                    let mut kept = without(step_attrs, &["title", "data-title"]);
                    kept.insert(0, Attr { name: "data-title".to_string(), value: Some(title) });
                    out.push_str(&format!("<section{}>", emit_attrs(&kept)));
                    converted = true;
                    steps += 1;
                    i = tag_end;
                    continue;
                }
                "section" | "article" => steps += 1,
                _ => {
                    if attr_value(&parse_attrs(attrs_str), &["data-title"]).is_some() {
                        steps += 1;
                    }
                }
            }
        }
        out.push_str(tag);
        i = tag_end;
    }
    if steps == 0 {
        return Err(format!("<didactum-stepper> has no steps. {STEPPER_FIX}"));
    }
    if converted {
        notes.push("didactum-stepper: converted <step title=\"...\"> into <section data-title=\"...\">".to_string());
    }
    Ok(format!("<didactum-stepper{}>{out}</didactum-stepper>", emit_attrs(&attrs)))
}

/// What models write in JavaScript, said in the plot formula language.
fn normalize_formula(raw: &str) -> String {
    let mut text = raw
        .replace("Math.PI", "pi")
        .replace("Math.E", "e")
        .replace("Math.", "")
        .replace("**", "^");
    let trimmed = text.trim();
    for prefix in ["y=", "y =", "f(x)=", "f(x) ="] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            text = rest.to_string();
            break;
        }
    }
    text.trim().to_string()
}

fn rewrite_plot(attrs: Vec<Attr>, inner: &str, notes: &mut Vec<String>) -> Result<String, String> {
    let mut renamed = false;
    let mut out: Vec<Attr> = Vec::new();
    for mut attr in attrs {
        let lower = attr.name.to_ascii_lowercase();
        if matches!(lower.as_str(), "fn" | "params" | "xmin" | "xmax" | "ymin" | "ymax") {
            attr.name = format!("data-{lower}");
            renamed = true;
        }
        if attr.name.eq_ignore_ascii_case("data-fn") {
            if let Some(value) = &attr.value {
                let fixed = normalize_formula(&decode_entities(value));
                if fixed != decode_entities(value) {
                    notes.push("didactum-plot: normalized the formula (Math./** to plain notation)".to_string());
                }
                attr.value = Some(fixed);
            }
        }
        out.push(attr);
    }
    if renamed {
        notes.push("didactum-plot: renamed fn/params/xmin/... to data-fn/data-params/data-xmin/...".to_string());
    }
    let formula = attr_value(&out, &["data-fn"]).unwrap_or("").to_string();
    let fail = |problem: String| format!("<didactum-plot> {problem}. {PLOT_FIX}");
    if formula.is_empty() {
        return Err(fail("has no formula (data-fn)".to_string()));
    }
    if let Some(bad) = formula
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || " _+-*/^().,".contains(*c)))
    {
        return Err(fail(format!("formula \"{formula}\" contains unsupported character '{bad}'")));
    }
    let mut depth = 0i32;
    for c in formula.chars() {
        depth += i32::from(c == '(') - i32::from(c == ')');
        if depth < 0 {
            break;
        }
    }
    if depth != 0 {
        return Err(fail(format!("formula \"{formula}\" has unbalanced parentheses")));
    }
    Ok(format!("<didactum-plot{}>{inner}</didactum-plot>", emit_attrs(&out)))
}

// ---------------------------------------------------------------------------------------------
// Slideshow decks: <didactum-deck> + <didactum-slide>
// ---------------------------------------------------------------------------------------------

const DECK: &str = "didactum-deck";
const SLIDE: &str = "didactum-slide";
/// The slide layouts kit.css styles.
pub const SLIDE_LAYOUTS: [&str; 6] = ["hero", "split", "diagram", "compare", "quiz", "summary"];
/// The deck palettes kit.css ships.
pub const DECK_THEMES: [&str; 3] = ["parchment", "chalk", "editorial"];
const DECK_FIX: &str = "Fix: <didactum-deck ratio=\"16:9\" theme=\"chalk\"><didactum-slide data-slide-id=\"intro\" data-title=\"Intro\" data-layout=\"hero\"><h1>Title</h1></didactum-slide>...</didactum-deck> with one unique data-slide-id per slide.";

/// A kebab-case id that works in a URL fragment and an attribute selector.
pub fn is_slide_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A stable slide id from what a model wrote (or from a title): kebab-case, `None` when there
/// is nothing usable in it. Non-Latin text still gets a stable id (`u-<hash>`).
pub fn slide_id_from(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if is_slide_id(raw) {
        return Some(raw.to_string());
    }
    if !raw.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut id = slugify(raw);
    id.truncate(64);
    while id.ends_with('-') {
        id.pop();
    }
    Some(id).filter(|id| is_slide_id(id))
}

fn is_ratio(raw: &str) -> bool {
    raw.split_once(':')
        .is_some_and(|(w, h)| [w, h].iter().all(|n| n.trim().parse::<u16>().is_ok_and(|v| v > 0)))
}

/// Visit every start tag outside comments and `<script>`/`<style>` text:
/// `visit(tag_start, tag_end, lowercase_name, attrs)`.
fn for_each_start_tag(html: &str, mut visit: impl FnMut(usize, usize, &str, &str)) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i = html[i..].find('<').map_or(len, |off| i + off);
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = html[i + 4..].find("-->").map_or(len, |off| i + 4 + off + 3);
            continue;
        }
        let tag_end = find_tag_end(html, i);
        if let Some((name, attrs, self_closing)) = parse_start_tag(&html[i..tag_end]) {
            let lower = name.to_ascii_lowercase();
            visit(i, tag_end, &lower, attrs);
            if !self_closing && (lower == "script" || lower == "style") {
                i = find_closing_raw_tag(html, tag_end, &lower);
                continue;
            }
        }
        i = tag_end;
    }
}

/// Canonicalize a deck: supported `theme`/`ratio` only, every slide with a unique stable
/// `data-slide-id` and a known `data-layout`, and every Study Kit element inside normalized too.
/// Slide tags that need no repair are kept byte for byte.
fn rewrite_deck(mut attrs: Vec<Attr>, inner: &str, notes: &mut Vec<String>, errors: &mut Vec<String>) -> String {
    attrs.retain(|a| {
        let name = a.name.to_ascii_lowercase();
        let value = a.value.as_deref().unwrap_or("").trim();
        let keep = match name.as_str() {
            "theme" => DECK_THEMES.contains(&value),
            "ratio" => is_ratio(value),
            _ => true,
        };
        if !keep {
            notes.push(format!("didactum-deck: dropped unsupported {name}=\"{value}\""));
        }
        keep
    });

    let nested = normalize_and_validate_study_kit(inner);
    notes.extend(nested.warnings);
    errors.extend(nested.errors);
    let inner = nested.html;

    let mut out = String::with_capacity(inner.len() + 64);
    let mut ids: Vec<String> = Vec::new();
    let mut last = 0usize;
    let mut nested_deck = false;
    for_each_start_tag(&inner, |start, end, name, attrs_str| {
        if name == DECK {
            nested_deck = true;
        }
        if name != SLIDE {
            return;
        }
        let number = ids.len() + 1;
        let mut slide = parse_attrs(attrs_str);
        let mut changed = false;

        let given = attr_value(&slide, &["data-slide-id"]).unwrap_or("").trim().to_string();
        let mut id = slide_id_from(&given).unwrap_or_default();
        if id.is_empty() || (ids.contains(&id) && id != given) {
            id = format!("slide-{number}");
        }
        if ids.contains(&id) {
            errors.push(format!(
                "<didactum-deck> has two slides with data-slide-id=\"{id}\"; every slide needs its own stable id. {DECK_FIX}"
            ));
        }
        if id != given {
            notes.push(format!("didactum-slide {number}: set data-slide-id=\"{id}\""));
            match slide.iter_mut().find(|a| a.name.eq_ignore_ascii_case("data-slide-id")) {
                Some(attr) => attr.value = Some(id.clone()),
                None => slide.insert(0, Attr { name: "data-slide-id".to_string(), value: Some(id.clone()) }),
            }
            changed = true;
        }
        if let Some(layout) = attr_value(&slide, &["data-layout"]).map(str::trim) {
            if !SLIDE_LAYOUTS.contains(&layout) {
                notes.push(format!(
                    "didactum-slide \"{id}\": dropped unknown data-layout=\"{layout}\" (use {})",
                    SLIDE_LAYOUTS.join(", ")
                ));
                slide = without(slide, &["data-layout"]);
                changed = true;
            }
        }
        ids.push(id);
        if changed {
            out.push_str(&inner[last..start]);
            out.push_str(&format!("<{SLIDE}{}>", emit_attrs(&slide)));
            last = end;
        }
    });
    out.push_str(&inner[last..]);

    if nested_deck {
        errors.push(format!("<didactum-deck> cannot contain another <didactum-deck>. {DECK_FIX}"));
    }
    if ids.is_empty() {
        errors.push(format!("<didactum-deck> has no <didactum-slide> children. {DECK_FIX}"));
    }
    format!("<{DECK}{}>{out}</{DECK}>", emit_attrs(&attrs))
}

/// Replace the `<didactum-slide>` whose `data-slide-id` is `slide_id` with `replacement` (one
/// complete `<didactum-slide>` element), leaving every other byte of `document` untouched. The
/// slide keeps its id: a replacement without one gets it, one with a different id is refused.
pub fn replace_slide(document: &str, slide_id: &str, replacement: &str) -> Result<String, String> {
    let wanted = slide_id.trim();
    let fix = format!(
        "slide_html must be one complete <didactum-slide data-slide-id=\"{wanted}\" ...>...</didactum-slide> element."
    );
    let new_slide = replacement.trim();
    let open_end = if new_slide.starts_with('<') { find_tag_end(new_slide, 0) } else { 0 };
    let Some((name, attrs_str, _)) = parse_start_tag(&new_slide[..open_end]) else {
        return Err(fix);
    };
    let closes_at_end = find_closing_raw_tag_positions(new_slide, open_end, SLIDE)
        .is_some_and(|(_, end)| end == new_slide.len());
    if !name.eq_ignore_ascii_case(SLIDE) || !closes_at_end {
        return Err(fix);
    }
    let new_slide = match attr_value(&parse_attrs(attrs_str), &["data-slide-id"]).map(str::trim) {
        Some(id) if id == wanted => new_slide.to_string(),
        Some(other) => {
            return Err(format!(
                "slide_html carries data-slide-id=\"{other}\" but slide_id is \"{wanted}\": keep slide ids stable."
            ))
        }
        None => format!("<{SLIDE} data-slide-id=\"{wanted}\"{}", &new_slide[1 + SLIDE.len()..]),
    };

    let mut ids = Vec::new();
    let mut found = None;
    for_each_start_tag(document, |start, end, name, attrs_str| {
        if name != SLIDE {
            return;
        }
        let id = attr_value(&parse_attrs(attrs_str), &["data-slide-id"]).unwrap_or("").trim().to_string();
        if id == wanted && found.is_none() {
            found = Some((start, end));
        }
        ids.push(id);
    });
    let Some((start, open_end)) = found else {
        return Err(format!(
            "No slide has data-slide-id=\"{wanted}\". The deck's slides are: {}. Call get_explainer to read the current deck.",
            if ids.is_empty() { "(none)".to_string() } else { ids.join(", ") }
        ));
    };
    let (_, close_end) = find_closing_raw_tag_positions(document, open_end, SLIDE)
        .ok_or_else(|| format!("The slide \"{wanted}\" is never closed in the saved deck; resend the whole deck as html."))?;
    Ok(format!("{}{new_slide}{}", &document[..start], &document[close_end..]))
}

// ---------------------------------------------------------------------------------------------
// Strict fragments: model-supplied slide bodies and inline SVG diagrams
// ---------------------------------------------------------------------------------------------

/// What [`sanitize_fragment`] kept, and how many elements and attributes it removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanFragment {
    pub html: String,
    pub stripped: usize,
}

/// Elements removed together with everything inside them. `<style>` goes too: inside inline
/// SVG it would restyle the whole page.
const DROP_WITH_CONTENT: [&str; 8] =
    ["script", "style", "iframe", "object", "embed", "foreignobject", "template", "noscript"];
/// Tags removed while their content stays.
const DROP_TAG: [&str; 11] =
    ["link", "meta", "base", "html", "head", "body", "form", "frame", "frameset", DECK, SLIDE];
const URL_ATTRS: [&str; 10] =
    ["href", "xlink:href", "src", "srcset", "action", "formaction", "poster", "data", "background", "ping"];

/// Decode `&#NN;` / `&#xHH;` references (the `;` is optional, as in browsers).
fn decode_numeric_refs(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find("&#") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let (hex, digits_from) = match after.as_bytes().first() {
            Some(b'x' | b'X') => (true, 1),
            _ => (false, 0),
        };
        let digits: String = after[digits_from..]
            .chars()
            .take_while(|c| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() })
            .collect();
        let decoded = u32::from_str_radix(&digits, if hex { 16 } else { 10 }).ok().and_then(char::from_u32);
        match decoded {
            Some(c) if !digits.is_empty() => {
                out.push(c);
                let mut consumed = digits_from + digits.len();
                if after[consumed..].starts_with(';') {
                    consumed += 1;
                }
                rest = &after[consumed..];
            }
            _ => {
                out.push_str("&#");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A URL attribute stays only when it cannot reach the network or run code: a `#fragment`, a
/// relative path, or an inline `data:image/...`.
fn is_unsafe_attr(name: &str, value: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.starts_with("on") {
        return true;
    }
    // Judge what the browser will see: entities decoded, then the blanks it ignores removed.
    let decoded = normalize_url(value);
    if URL_ATTRS.contains(&name.as_str()) {
        let scheme = decoded.split(['/', '#', '?']).next().unwrap_or("");
        return decoded.starts_with("//") || (scheme.contains(':') && !decoded.starts_with("data:image/"));
    }
    name == "style" && ["//", "javascript:", "expression(", "@import"].iter().any(|bad| decoded.contains(bad))
}

/// Sanitize an HTML or SVG fragment a model supplied for one slide: drops scripts, styles,
/// frames, `<foreignObject>`, event handlers and every URL that could reach the network, and keeps
/// clean markup (`viewBox`, `data-build`, `data-slide-id`, `class`, `fill`...) as written.
pub fn sanitize_fragment(fragment: &str) -> CleanFragment {
    let html = fragment.trim();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut stripped = 0usize;
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map_or(len, |off| i + off);
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = html[i + 4..].find("-->").map_or(len, |off| i + 4 + off + 3);
            continue;
        }
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            i = find_tag_end(html, i);
            continue;
        }
        let tag_end = find_tag_end(html, i);
        let tag = &html[i..tag_end];
        if let Some(inner) = tag.strip_prefix("</").and_then(|t| t.strip_suffix('>')) {
            let name = inner.trim().to_ascii_lowercase();
            if !(DROP_TAG.contains(&name.as_str()) || DROP_WITH_CONTENT.contains(&name.as_str())) {
                out.push_str(tag);
            }
            i = tag_end;
            continue;
        }
        let Some((name, attrs_str, self_closing)) = parse_start_tag(tag) else {
            // A bare `<` in text (`a < b`).
            out.push_str("&lt;");
            i += 1;
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if DROP_WITH_CONTENT.contains(&lower.as_str()) {
            stripped += 1;
            i = if self_closing {
                tag_end
            } else {
                find_closing_raw_tag_optional(html, tag_end, &lower).unwrap_or(len)
            };
            continue;
        }
        if DROP_TAG.contains(&lower.as_str()) {
            stripped += 1;
            i = tag_end;
            continue;
        }
        let attrs = parse_attrs(attrs_str);
        let before = attrs.len();
        let kept: Vec<Attr> = attrs
            .into_iter()
            .filter(|a| !is_unsafe_attr(&a.name, a.value.as_deref().unwrap_or("")))
            .collect();
        stripped += before - kept.len();
        out.push_str(&format!("<{name}{}{}>", emit_attrs(&kept), if self_closing { " /" } else { "" }));
        i = tag_end;
    }
    CleanFragment { html: out, stripped }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_external_scripts_links_imports_and_iframes_while_preserving_study_kit() {
        let input = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Inter">
  <link rel="stylesheet" href="//cdn.example.com/theme.css">
  <script src="https://cdn.jsdelivr.net/npm/chart.js"></script>
  <script src="//unpkg.com/katex/dist/katex.min.js"></script>
  <style>
    @import url("https://cdn.example.com/fonts.css");
    @import 'http://cdn.example.com/reset.css';
    body { background: #F5F1E8; color: #15251F; }
  </style>
</head>
<body>
  <main>
    <svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="40" /></svg>
    <canvas id="wave" width="320" height="120"></canvas>
    <didactum-quiz title="Wave Check"><script type="application/json">[{"q":"Q?","options":["a","b"],"answer":1}]</script></didactum-quiz>
    <didactum-flashcards title="Key Terms"><script type="application/json">[{"front":"f","back":"b"}]</script></didactum-flashcards>
    <didactum-stepper><section data-title="One">a</section></didactum-stepper>
    <didactum-plot data-fn="sin(x)"></didactum-plot>
    <iframe src="https://evil.example/embed">fallback</iframe>
  </main>
  <script>
    const msg = "inline script stays intact even mentioning <iframe>";
    document.getElementById('wave').dataset.ready = msg;
  </script>
</body>
</html>"#;

        let report = sanitize_explainer_html(input);
        assert_eq!(report.stripped_external_scripts, 2);
        assert_eq!(report.stripped_external_links, 2);
        assert_eq!(report.stripped_external_imports, 2);
        assert_eq!(report.stripped_iframes, 1);
        assert!(!report.wrapped_fragment);

        assert!(!report.html.contains("cdn.jsdelivr.net"));
        assert!(!report.html.contains("unpkg.com"));
        assert!(!report.html.contains("fonts.googleapis.com"));
        assert!(!report.html.contains("cdn.example.com"));
        assert!(!report.html.contains("evil.example"));
        assert!(!report.html.contains("<iframe src="));

        assert!(report.html.contains("body { background: #F5F1E8; color: #15251F; }"));
        assert!(report.html.contains("<svg viewBox=\"0 0 100 100\">"));
        assert!(report.html.contains("<canvas id=\"wave\""));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.html.contains("<didactum-quiz title=\"Wave Check\">"));
        assert!(report.html.contains("<didactum-flashcards title=\"Key Terms\">"));
        assert!(report.html.contains("<didactum-stepper><section data-title=\"One\">a</section></didactum-stepper>"));
        assert!(report.html.contains("<didactum-plot data-fn=\"sin(x)\"></didactum-plot>"));
        assert!(report.html.contains("inline script stays intact even mentioning <iframe>"));
    }

    #[test]
    fn obfuscated_external_loads_and_network_embeds_are_stripped() {
        let doc = |head: &str| format!("<!doctype html><html><head>{head}</head><body><p>ok</p></body></html>");
        let cases = [
            r#"<script src="&#104;ttps://evil.example/a.js"></script>"#,
            r#"<script src="ht&#x09;tps://evil.example/a.js"></script>"#,
            r#"<script src="&#x2F;&#x2F;evil.example/a.js"></script>"#,
            r#"<link rel="stylesheet" href="HTTPS&colon;//evil.example/a.css">"#,
            r#"<link rel="stylesheet" href="&#104;ttp://evil.example/a.css">"#,
            r#"<meta http-equiv="refresh" content="0;url=https://evil.example">"#,
            r#"<base href="https://evil.example/">"#,
            r#"<object data="https://evil.example/x.swf"></object>"#,
            r#"<embed src="https://evil.example/x">"#,
        ];
        for head in cases {
            let report = sanitize_explainer_html(&doc(head));
            assert!(!report.html.contains("evil.example"), "{head} -> {}", report.html);
            assert!(report.total_stripped() > 0, "{head}");
        }
        let local = sanitize_explainer_html(&doc(r#"<script src="app.js"></script><meta charset="utf-8"><meta name="viewport" content="width=device-width"><link rel="icon" href="data:image/png;base64,AAAA">"#));
        assert_eq!(local.total_stripped(), 0);
        assert!(local.html.contains(r#"<script src="app.js">"#) && local.html.contains("viewport"));
    }

    #[test]
    fn wraps_html_fragments_in_valid_doctype_document() {
        let fragment = r#"<section><h1>Fourier Transform</h1><didactum-plot data-fn="sin(x)"></didactum-plot></section>"#;
        let report = sanitize_explainer_html(fragment);

        assert!(report.wrapped_fragment);
        assert_eq!(report.total_stripped(), 0);
        assert!(report.html.starts_with("<!doctype html>"));
        // No `lang`: the runtime gives the page the learner's language when it is served.
        assert!(report.html.contains("<html>\n<head>"));
        assert!(report.html.contains("<didactum-plot data-fn=\"sin(x)\"></didactum-plot>"));
        assert!(report.html.contains("</html>"));
    }

    fn kit_json(html: &str) -> Value {
        let open = "<script type=\"application/json\">";
        let start = html.find(open).expect("canonical json script") + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        serde_json::from_str(&html[start..end]).unwrap()
    }

    #[test]
    fn sanitize_is_idempotent_utf8_safe_and_strips_fences_and_repeated_doctypes() {
        let messy = "Here you go:\n```html\n<!doctype html>\n<!DOCTYPE html>\n<!doctype html>\n<html><body><p>héllo — 日本語</p></body></html>\n```\n";
        let once = sanitize_explainer_html(messy);
        assert_eq!(once.html.matches("<!doctype").count(), 1, "{}", once.html);
        assert!(!once.html.contains("```"));
        assert!(once.html.starts_with("<!doctype html>\n<html>"));
        assert_eq!(sanitize_explainer_html(&once.html).html, once.html);

        // Multibyte text around byte offsets 14/15 used to panic on a char boundary.
        for fragment in ["<日本語 x", "日本語日本語日本語 <p>x</p>", "ééééééé<html>é", "<p>日本語</p><style>@import 日本語日本語;</style>"] {
            let report = sanitize_explainer_html(fragment);
            assert_eq!(sanitize_explainer_html(&report.html).html, report.html, "{fragment}");
        }

        let wrapped = sanitize_explainer_html("<section>x</section>");
        assert_eq!(sanitize_explainer_html(&wrapped.html).html, wrapped.html);
    }

    #[test]
    fn study_kit_normalizer_repairs_every_shape_models_emit() {
        let quiz_shapes = [
            r#"<didactum-quiz><script type="application/json">{"questions":[{"prompt":"Q?","choices":["a","b"],"correctIndex":1,"explanation":"e","concept":"c"}]}</script></didactum-quiz>"#,
            r#"<didactum-quiz><script type="application/json">{"items":[{"q":"Q?","options":["a","b"],"answer":"b","explanation":"e","concept":"c",}]}</script></didactum-quiz>"#,
            r#"<didactum-quiz data-questions='[{"question":"Q?","options":["a","b"],"correct":"B","explanation":"e","concept":"c"}]'></didactum-quiz>"#,
            r#"<didactum-quiz><question data-explanation="e" data-concept="c" data-answer="b">Q?<choice>a</choice><choice>b</choice></question></didactum-quiz>"#,
            r#"<didactum-quiz><question data-concept="c"><prompt>Q?</prompt><choice>a</choice><choice correct>b</choice><explanation>e</explanation></question></didactum-quiz>"#,
        ];
        let want = json!([{"q":"Q?","options":["a","b"],"answer":1,"explanation":"e","concept":"c"}]);
        for shape in quiz_shapes {
            let report = normalize_and_validate_study_kit(shape);
            assert!(report.errors.is_empty(), "{shape}: {:?}", report.errors);
            assert_eq!(kit_json(&report.html), want, "{shape}");
            assert!(!report.html.contains("<question") && !report.html.contains("data-questions"));
            assert_eq!(normalize_and_validate_study_kit(&report.html).html, report.html);
        }

        let cards = [
            r#"<didactum-flashcards><script type="application/json">{"cards":[{"term":"f","definition":"b","hint":"h"}]}</script></didactum-flashcards>"#,
            r#"<didactum-flashcards><script type="application/json">{"flashcards":[{"front":"f","back":"b","hint":"h"}]}</script></didactum-flashcards>"#,
            r#"<didactum-flashcards><card><front>f</front><back>b</back><hint>h</hint></card></didactum-flashcards>"#,
        ];
        for shape in cards {
            let report = normalize_and_validate_study_kit(shape);
            assert!(report.errors.is_empty(), "{shape}: {:?}", report.errors);
            assert_eq!(kit_json(&report.html), json!([{"front":"f","back":"b","hint":"h"}]), "{shape}");
            assert_eq!(normalize_and_validate_study_kit(&report.html).html, report.html);
        }

        let stepper = normalize_and_validate_study_kit(
            r#"<didactum-stepper><step title="Setup">a</step><step title='B "q"'>b</step></didactum-stepper>"#,
        );
        assert!(stepper.errors.is_empty(), "{:?}", stepper.errors);
        assert_eq!(
            stepper.html,
            r#"<didactum-stepper><section data-title="Setup">a</section><section data-title='B "q"'>b</section></didactum-stepper>"#
        );

        let plot = normalize_and_validate_study_kit(
            r#"<didactum-plot fn="y = Math.sin(x) ** 2 + Math.PI" params='{"a":1}' xmin="-3" ymax="2"></didactum-plot>"#,
        );
        assert!(plot.errors.is_empty(), "{:?}", plot.errors);
        assert_eq!(
            plot.html,
            r#"<didactum-plot data-fn="sin(x) ^ 2 + pi" data-params='{"a":1}' data-xmin="-3" data-ymax="2"></didactum-plot>"#
        );
        assert_eq!(normalize_and_validate_study_kit(&plot.html).html, plot.html);
    }

    #[test]
    fn study_kit_validator_rejects_what_cannot_render_with_the_exact_fix() {
        let broken = [
            (r#"<didactum-quiz><script type="application/json">[{oops</script></didactum-quiz>"#, "unparseable"),
            (r#"<didactum-quiz></didactum-quiz>"#, "no questions"),
            (r#"<didactum-quiz><script type="application/json">[{"q":"Q?","options":["a","b"],"answer":"zzz"}]</script></didactum-quiz>"#, "question 1"),
            (r#"<didactum-quiz><script type="application/json">[{"q":"Q?","options":["a","b"],"answer":5}]</script></didactum-quiz>"#, "0-based"),
            (r#"<didactum-flashcards><script type="application/json">[{"front":"f"}]</script></didactum-flashcards>"#, "no \"back\""),
            (r#"<didactum-stepper><p>nothing</p></didactum-stepper>"#, "no steps"),
            (r#"<didactum-plot data-fn="x²"></didactum-plot>"#, "unsupported character"),
            (r#"<didactum-plot data-fn="sin(x"></didactum-plot>"#, "unbalanced"),
        ];
        for (html, expect) in broken {
            let report = sanitize_explainer_html(html);
            assert_eq!(report.errors.len(), 1, "{html}: {:?}", report.errors);
            assert!(report.errors[0].contains(expect), "{html}: {}", report.errors[0]);
            assert!(report.errors[0].contains("Fix:"), "{html}: {}", report.errors[0]);
        }
    }
}
