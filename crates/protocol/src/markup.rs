//! The one tolerant HTML scanner, entity decoder, code-fence stripper, and HTML document composer:
//! lesson sanitizing, offline export, live content serving, search indexing, Cast recaps, and LAN
//! Study sealing all read and assemble markup through here.

use serde::Serialize;
use serde_json::Value;

use crate::brand;
use crate::escape::{escape_attr_quotes, escape_attr_text, escape_html, escape_script_json};

pub fn find_tag_end(html: &str, start: usize) -> usize {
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

/// Past the `-->` of the comment opening at `start`, or the end of an unclosed one.
pub fn comment_end(html: &str, start: usize) -> usize {
    html[start + 4..].find("-->").map_or(html.len(), |e| start + 4 + e + 3)
}

/// Elements that never have a closing tag.
pub fn is_void_element(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
        "track", "wbr",
    ]
    .iter()
    .any(|v| name.eq_ignore_ascii_case(v))
}

/// The name a `</name>` tag closes.
pub fn closing_tag_name(tag: &str) -> Option<&str> {
    Some(tag.strip_prefix("</")?.strip_suffix('>')?.trim())
}

pub fn parse_start_tag(tag: &str) -> Option<(&str, &str, bool)> {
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

pub fn find_closing_raw_tag_positions(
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

/// Where the content of a raw-text element opened just before `from` ends, and where its closing
/// tag ends. An unclosed element runs to the end of `html`.
pub fn raw_element_bounds(html: &str, from: usize, tag_name: &str) -> (usize, usize) {
    find_closing_raw_tag_positions(html, from, tag_name).unwrap_or((html.len(), html.len()))
}

/// The end of the element opened just before `from`, counting nested elements of the same name.
/// An unclosed element gives up only the text up to the next tag.
pub fn element_end(html: &str, from: usize, name: &str) -> usize {
    let mut depth = 1usize;
    let mut i = from;
    while let Some(offset) = html[i..].find('<') {
        let start = i + offset;
        if html[start..].starts_with("<!--") {
            i = comment_end(html, start);
            continue;
        }
        let tag_end = find_tag_end(html, start);
        let tag = &html[start..tag_end];
        if let Some(closed) = closing_tag_name(tag) {
            if closed.eq_ignore_ascii_case(name) {
                depth -= 1;
                if depth == 0 {
                    return tag_end;
                }
            }
        } else if let Some((inner, _, self_closing)) = parse_start_tag(tag) {
            if inner.eq_ignore_ascii_case("script") || inner.eq_ignore_ascii_case("style") {
                i = raw_element_bounds(html, tag_end, inner).1;
                continue;
            }
            if inner.eq_ignore_ascii_case(name) && !self_closing {
                depth += 1;
            }
        }
        i = tag_end;
    }
    html[from..].find('<').map_or(html.len(), |o| from + o)
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub name: String,
    pub value: Option<String>,
}

pub fn parse_attrs(attrs: &str) -> Vec<Attr> {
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

pub fn attr_value<'a>(attrs: &'a [Attr], names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|wanted| {
        attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(wanted))
            .and_then(|a| a.value.as_deref())
    })
}

/// The named references lessons actually carry: markup escapes, typography, common symbols and the
/// ones that can spell out a URL.
fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        "hellip" => '\u{2026}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201C}',
        "rdquo" => '\u{201D}',
        "laquo" => '\u{AB}',
        "raquo" => '\u{BB}',
        "bull" => '\u{2022}',
        "middot" => '\u{B7}',
        "copy" => '\u{A9}',
        "reg" => '\u{AE}',
        "trade" => '\u{2122}',
        "deg" => '\u{B0}',
        "plusmn" => '\u{B1}',
        "times" => '\u{D7}',
        "divide" => '\u{F7}',
        "minus" => '\u{2212}',
        "larr" => '\u{2190}',
        "rarr" => '\u{2192}',
        "colon" => ':',
        "sol" => '/',
        "Tab" => '\t',
        "NewLine" => '\n',
        _ => return None,
    })
}

/// The character reference `s` starts with, and how many bytes it takes. Numeric references may
/// drop the `;`, as browsers allow; named ones may not.
pub fn decode_entity(s: &str) -> Option<(char, usize)> {
    let body = s.strip_prefix('&')?;
    let (ch, mut used) = if let Some(number) = body.strip_prefix('#') {
        let (radix, digits) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (16, hex),
            None => (10, number),
        };
        let count = digits.bytes().take_while(|b| char::from(*b).is_digit(radix)).count();
        let code = u32::from_str_radix(&digits[..count], radix).ok()?;
        (char::from_u32(code)?, s.len() - digits.len() + count)
    } else {
        let count = body.bytes().take_while(u8::is_ascii_alphanumeric).count();
        if body.as_bytes().get(count) != Some(&b';') {
            return None;
        }
        (named_entity(&body[..count])?, 1 + count)
    };
    if s.as_bytes().get(used) == Some(&b';') {
        used += 1;
    }
    Some((ch, used))
}

/// Decodes every character reference once: `&amp;lt;` is the text `&lt;`.
pub fn decode_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let (ch, used) = decode_entity(rest).unwrap_or(('&', 1));
        out.push(ch);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

/// What follows an opening fence: the info line is dropped, as is the last fence and what trails it.
fn fenced_body(after_open: &str) -> &str {
    let body = after_open.find('\n').map_or(after_open, |nl| &after_open[nl + 1..]);
    body.rfind("```").map_or(body, |end| &body[..end]).trim()
}

/// The body of a reply that opens with a code fence, else the trimmed reply.
pub fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("```").map_or(trimmed, fenced_body)
}

/// The HTML inside a reply that fences its whole document, optionally after a line of prose.
/// Fences inside real markup (a `<pre>` sample) are left alone: the text before the first fence
/// must contain no tags.
pub fn strip_document_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    match trimmed.split_once("```") {
        Some((before, after_open)) if !before.contains('<') => fenced_body(after_open),
        _ => trimmed,
    }
}

/// Visible text of an HTML fragment: tags dropped, entities decoded, whitespace collapsed.
pub fn inner_text(fragment: &str) -> String {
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

pub struct Block<'a> {
    pub name: String,
    pub attrs: Vec<Attr>,
    pub inner: &'a str,
}

/// The `names` elements of `html` (not nested), plus the text left once they are removed.
pub fn extract_blocks<'a>(html: &'a str, names: &[&str]) -> (Vec<Block<'a>>, String) {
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
pub fn repair_json(raw: &str) -> String {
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

pub fn parse_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(raw.trim())
        .or_else(|_| serde_json::from_str::<Value>(&repair_json(raw.trim())))
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// Canonical appearance (theme & skin) validation
// ---------------------------------------------------------------------------------------------

pub const DEFAULT_THEME: &str = "light";
pub const DEFAULT_SKIN: &str = "classic";
pub const VALID_THEMES: [&str; 3] = ["light", "dark", "system"];
pub const VALID_SKINS: [&str; 3] = ["classic", "modern", "minimalist"];

/// Default skin string for serde `#[serde(default = "protocol::markup::default_skin")]`.
pub fn default_skin() -> String {
    DEFAULT_SKIN.to_string()
}

/// Validates a persisted theme preference (`"light"`, `"dark"`, or `"system"`).
pub fn validate_theme(theme: &str) -> Option<&'static str> {
    match theme.trim() {
        "light" => Some("light"),
        "dark" => Some("dark"),
        "system" => Some("system"),
        _ => None,
    }
}

/// Validates a persisted skin preference (`"classic"`, `"modern"`, or `"minimalist"`).
pub fn validate_skin(skin: &str) -> Option<&'static str> {
    match skin.trim() {
        "classic" => Some("classic"),
        "modern" => Some("modern"),
        "minimalist" => Some("minimalist"),
        _ => None,
    }
}

/// Normalizes a theme for `<html data-theme="...">` and bootstrap payloads (`"light"` or `"dark"`;
/// `"system"` or unknown yields `None` so the document follows OS color scheme).
pub fn normalize_html_theme(theme: &str) -> Option<&'static str> {
    match theme.trim() {
        "light" => Some("light"),
        "dark" => Some("dark"),
        _ => None,
    }
}

/// Normalizes a skin name, falling back to [`DEFAULT_SKIN`] (`"classic"`).
pub fn normalize_skin(skin: &str) -> &'static str {
    validate_skin(skin).unwrap_or(DEFAULT_SKIN)
}

// ---------------------------------------------------------------------------------------------
// Tag & attribute serialization and comment/raw-element-safe scanning
// ---------------------------------------------------------------------------------------------

/// Serializes HTML attributes onto `out`, preserving single quotes around JSON values that contain
/// double quotes without single quotes.
pub fn push_attrs(out: &mut String, attrs: &[Attr]) {
    for attr in attrs {
        out.push(' ');
        out.push_str(&attr.name);
        if let Some(value) = &attr.value {
            if value.contains('"') && !value.contains('\'') {
                out.push_str("='");
                out.push_str(value);
                out.push('\'');
            } else {
                out.push_str("=\"");
                out.push_str(&escape_attr_quotes(value));
                out.push('"');
            }
        }
    }
}

/// Serializes HTML attributes into a leading-space string (or empty if `attrs` is empty).
pub fn emit_attrs(attrs: &[Attr]) -> String {
    let mut out = String::new();
    push_attrs(&mut out, attrs);
    out
}

/// Serializes an HTML start tag `<name ...>` onto `out`.
pub fn push_start_tag(out: &mut String, name: &str, attrs: &[Attr]) {
    out.push('<');
    out.push_str(name);
    push_attrs(out, attrs);
    out.push('>');
}

/// `<!doctype ...>` in any case. Byte-wise, so multibyte text never lands on a char boundary.
pub fn is_doctype(declaration: &str) -> bool {
    declaration
        .as_bytes()
        .get(..9)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"<!doctype"))
}

struct TagSpan<'a> {
    start: usize,
    end: usize,
    name_raw: &'a str,
    name_lower: String,
    attrs_raw: &'a str,
    is_end: bool,
}

fn scan_tags<'a>(html: &'a str, mut visit: impl FnMut(TagSpan<'a>) -> bool) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i = html[i..].find('<').map_or(len, |off| i + off);
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = comment_end(html, i);
            continue;
        }
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            i = find_tag_end(html, i);
            continue;
        }
        let tag_end = find_tag_end(html, i);
        let tag = &html[i..tag_end];
        if let Some(closed) = closing_tag_name(tag) {
            if !visit(TagSpan {
                start: i,
                end: tag_end,
                name_raw: closed,
                name_lower: closed.to_ascii_lowercase(),
                attrs_raw: "",
                is_end: true,
            }) {
                break;
            }
        } else if let Some((name, attrs_raw, self_closing)) = parse_start_tag(tag) {
            let name_lower = name.to_ascii_lowercase();
            let is_raw = !self_closing && (name_lower == "script" || name_lower == "style");
            if !visit(TagSpan {
                start: i,
                end: tag_end,
                name_raw: name,
                name_lower: name_lower.clone(),
                attrs_raw,
                is_end: false,
            }) {
                break;
            }
            if is_raw {
                i = raw_element_bounds(html, tag_end, &name_lower).1;
                continue;
            }
        }
        i = tag_end;
    }
}

/// True when `html` contains a real `<target ...>` start tag outside comments, declarations, and
/// `<script>`/`<style>` raw bodies.
pub fn contains_start_tag(html: &str, target: &str) -> bool {
    let mut found = false;
    scan_tags(html, |span| {
        if !span.is_end && span.name_lower.eq_ignore_ascii_case(target) {
            found = true;
            return false;
        }
        true
    });
    found
}

/// Builds `<script{extra_attr}>window.__DIDACTUM__={safe_json};</script>` with script-safe JSON escaping.
pub fn bootstrap_script_tag<T: Serialize>(payload: &T, extra_attr: Option<&str>) -> String {
    let raw_json = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let safe_json = escape_script_json(&raw_json);
    let attr = extra_attr
        .filter(|a| !a.is_empty())
        .map(|a| format!(" {a}"))
        .unwrap_or_default();
    format!(
        "<script{attr}>window.{}={safe_json};</script>",
        brand::RUNTIME_BOOT_GLOBAL
    )
}

// ---------------------------------------------------------------------------------------------
// Canonical HTML document composer
// ---------------------------------------------------------------------------------------------

fn has_meta_charset(html: &str) -> bool {
    let mut found = false;
    scan_tags(html, |span| {
        if !span.is_end
            && span.name_lower == "meta"
            && parse_attrs(span.attrs_raw)
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case("charset"))
        {
            found = true;
            return false;
        }
        true
    });
    found
}

/// The one HTML document composer: builds standalone pages, normalizes doctypes and fragments,
/// inserts `<head>`/`<body>` scripts, applies `data-theme`/`data-skin`/`lang`/`dir`, and rewrites
/// `<meta http-equiv="Content-Security-Policy">` policies without touching comments or `<script>` text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlDocument {
    html: String,
}

impl HtmlDocument {
    pub fn from_html(html: impl Into<String>) -> Self {
        Self { html: html.into() }
    }

    pub fn as_str(&self) -> &str {
        &self.html
    }

    pub fn into_html(self) -> String {
        self.html
    }

    /// Assembles a canonical HTML5 document from a title, `<head>` tags, and `<body>` content.
    pub fn compose(title: &str, head_tags: &str, body: &str) -> Self {
        let safe_title = escape_html(title);
        let mut head = String::new();
        if !has_meta_charset(head_tags) {
            head.push_str("<meta charset=\"utf-8\">\n");
        }
        head.push_str(&format!("<title>{safe_title}</title>"));
        let trimmed_head = head_tags.trim();
        if !trimmed_head.is_empty() {
            head.push('\n');
            head.push_str(trimmed_head);
        }
        Self {
            html: format!(
                "<!doctype html>\n<html>\n<head>\n{head}\n</head>\n<body>\n{body}\n</body>\n</html>"
            ),
        }
    }

    /// Wraps a sanitized HTML fragment in the standard explainer shell.
    pub fn wrap_fragment(fragment: &str) -> Self {
        Self::compose(
            "Didactum Explainer",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            fragment,
        )
    }

    /// Strips any `<!doctype ...>` declarations outside comments/raw elements.
    fn strip_doctypes(html: &str) -> String {
        let bytes = html.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len + 16);
        let mut i = 0usize;
        while i < len {
            if bytes[i] != b'<' {
                let next = html[i..].find('<').map_or(len, |off| i + off);
                out.push_str(&html[i..next]);
                i = next;
                continue;
            }
            if html[i..].starts_with("<!--") {
                let end = comment_end(html, i);
                out.push_str(&html[i..end]);
                i = end;
                continue;
            }
            if i + 1 < len && bytes[i + 1] == b'!' {
                let end = find_tag_end(html, i);
                if !is_doctype(&html[i..end]) {
                    out.push_str(&html[i..end]);
                }
                i = end;
                continue;
            }
            let tag_end = find_tag_end(html, i);
            let tag = &html[i..tag_end];
            if let Some((name, _, self_closing)) = parse_start_tag(tag) {
                if !self_closing && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style")) {
                    let raw_end = raw_element_bounds(html, tag_end, name).1;
                    out.push_str(&html[i..raw_end]);
                    i = raw_end;
                    continue;
                }
            }
            out.push_str(tag);
            i = tag_end;
        }
        out
    }

    /// Strips any `<!doctype ...>` declarations outside comments/raw elements and prepends one
    /// canonical `<!doctype html>`.
    pub fn normalize_doctype(self) -> Self {
        let stripped = Self::strip_doctypes(&self.html);
        Self {
            html: format!("<!doctype html>\n{}", stripped.trim()),
        }
    }

    /// Ensures the document has `<head>` and inserts `head_tags` inside it (or wraps a fragment
    /// with `fallback_title` when no `<head>` or `<body>` exists).
    pub fn ensure_head_and_insert(&mut self, fallback_title: &str, head_tags: &str) {
        let mut html_end: Option<usize> = None;
        let mut head_end: Option<usize> = None;
        let mut body_start: Option<usize> = None;
        scan_tags(&self.html, |span| {
            if !span.is_end {
                match span.name_lower.as_str() {
                    "html" if html_end.is_none() => html_end = Some(span.end),
                    "head" if head_end.is_none() => head_end = Some(span.end),
                    "body" if body_start.is_none() => body_start = Some(span.start),
                    _ => {}
                }
            }
            head_end.is_none() || body_start.is_none()
        });

        let trimmed_tags = head_tags.trim();
        if let Some(idx) = head_end {
            if !trimmed_tags.is_empty() {
                self.html.insert_str(idx, &format!("\n{trimmed_tags}\n"));
            }
            return;
        }

        let safe_title = escape_html(fallback_title);
        let head_block = if trimmed_tags.is_empty() {
            format!("<head>\n<title>{safe_title}</title>\n</head>\n")
        } else {
            format!("<head>\n<title>{safe_title}</title>\n{trimmed_tags}\n</head>\n")
        };

        if let Some(idx) = body_start {
            self.html.insert_str(idx, &head_block);
            if html_end.is_none() {
                let stripped = Self::strip_doctypes(&self.html);
                *self = Self::from_html(format!(
                    "<!doctype html>\n<html>\n{}\n</html>",
                    stripped.trim()
                ));
            }
        } else if let Some(idx) = html_end {
            self.html.insert_str(idx, &format!("\n{head_block}"));
        } else {
            let clean = Self::strip_doctypes(&self.html);
            *self = Self::compose(fallback_title, head_tags, clean.trim());
        }
    }

    /// Sets `data-theme`, `data-skin`, `lang`, and `dir` on `<html ...>` when provided and not
    /// already present.
    pub fn apply_appearance(
        &mut self,
        theme: Option<&str>,
        skin: Option<&str>,
        lang: Option<&str>,
        dir: Option<&str>,
    ) {
        let mut target: Option<(usize, usize, String, String)> = None;
        scan_tags(&self.html, |span| {
            if !span.is_end && span.name_lower == "html" {
                target = Some((
                    span.start,
                    span.end,
                    span.name_raw.to_string(),
                    span.attrs_raw.to_string(),
                ));
                return false;
            }
            true
        });
        let Some((start, end, name_raw, attrs_raw)) = target else {
            return;
        };
        let mut attrs = parse_attrs(&attrs_raw);
        let mut changed = false;
        for (name, value) in [
            ("lang", lang),
            ("dir", dir),
            ("data-theme", theme),
            ("data-skin", skin),
        ] {
            if let Some(val) = value {
                if !attrs.iter().any(|a| a.name.eq_ignore_ascii_case(name)) {
                    attrs.push(Attr {
                        name: name.to_string(),
                        value: Some(escape_html(val)),
                    });
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        let mut replacement = String::new();
        push_start_tag(&mut replacement, &name_raw, &attrs);
        self.html.replace_range(start..end, &replacement);
    }

    /// Inserts `snippet` immediately before the first `<script ...>` start tag carrying `attr_name`.
    pub fn insert_before_script_attr(&mut self, attr_name: &str, snippet: &str) -> bool {
        let mut target: Option<usize> = None;
        scan_tags(&self.html, |span| {
            if !span.is_end
                && span.name_lower == "script"
                && parse_attrs(span.attrs_raw)
                    .iter()
                    .any(|a| a.name.eq_ignore_ascii_case(attr_name))
            {
                target = Some(span.start);
                return false;
            }
            true
        });
        let Some(at) = target else {
            return false;
        };
        self.html.insert_str(at, snippet);
        true
    }

    /// Rewrites `connect-src 'none'` inside `<meta http-equiv="Content-Security-Policy" content="...">`.
    pub fn rewrite_csp_connect_src(&mut self, connect_src: &str) -> bool {
        let mut target: Option<(usize, usize, String, Vec<Attr>)> = None;
        scan_tags(&self.html, |span| {
            if !span.is_end && span.name_lower == "meta" {
                let attrs = parse_attrs(span.attrs_raw);
                let is_csp = attr_value(&attrs, &["http-equiv"])
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("content-security-policy"))
                    && attr_value(&attrs, &["content"])
                        .is_some_and(|c| decode_entities(c).contains("connect-src 'none'"));
                if is_csp {
                    target = Some((span.start, span.end, span.name_raw.to_string(), attrs));
                    return false;
                }
            }
            true
        });
        let Some((start, end, name_raw, mut attrs)) = target else {
            return false;
        };
        let mut updated = false;
        for attr in &mut attrs {
            if attr.name.eq_ignore_ascii_case("content") {
                if let Some(raw) = &attr.value {
                    let decoded = decode_entities(raw);
                    if decoded.contains("connect-src 'none'") {
                        let rewritten = decoded.replacen(
                            "connect-src 'none'",
                            &format!("connect-src {connect_src}"),
                            1,
                        );
                        attr.value = Some(escape_attr_text(&rewritten));
                        updated = true;
                    }
                }
            }
        }
        if !updated {
            return false;
        }
        let mut replacement = String::new();
        push_start_tag(&mut replacement, &name_raw, &attrs);
        self.html.replace_range(start..end, &replacement);
        true
    }

    /// Inserts `snippet` right before the last `</body>` closing tag (or `</html>` / EOF if absent).
    pub fn append_to_body(&mut self, snippet: &str) {
        let mut body_close: Option<usize> = None;
        let mut html_close: Option<usize> = None;
        scan_tags(&self.html, |span| {
            if span.is_end {
                if span.name_lower == "body" {
                    body_close = Some(span.start);
                } else if span.name_lower == "html" {
                    html_close = Some(span.start);
                }
            }
            true
        });
        let at = body_close.or(html_close).unwrap_or(self.html.len());
        self.html.insert_str(at, snippet);
    }
}

// ---------------------------------------------------------------------------------------------
// Streaming UTF-8 / UTF-16 BOM-aware <head> tag injector
// ---------------------------------------------------------------------------------------------

pub const HELD_MOST: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum BomState {
    Detecting(Vec<u8>),
    Utf8,
    Utf16 {
        little_endian: bool,
        pending_byte: Option<u8>,
        pending_high_surrogate: Option<u16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlState {
    Data,
    TagOpen,
    ClosingTag,
    MarkupDeclStart,
    CommentDash1,
    DoctypeOrDecl { quote: Option<u8> },
    Comment,
    CommentEndDash,
    CommentEnd,
    CommentEndBang,
    StartTagName,
    StartTagRest { quote: Option<u8> },
}

pub struct HtmlTagInjector {
    tags: Vec<u8>,
    bom: BomState,
    state: HtmlState,
    placed: bool,
    held: Vec<u8>,
    tag_name: Vec<u8>,
}

impl HtmlTagInjector {
    pub fn new(tags: impl Into<String>) -> Self {
        Self {
            tags: tags.into().into_bytes(),
            bom: BomState::Detecting(Vec::with_capacity(3)),
            state: HtmlState::Data,
            placed: false,
            held: Vec::new(),
            tag_name: Vec::new(),
        }
    }

    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if chunk.is_empty() {
            return;
        }
        let mut idx = 0usize;
        if let BomState::Detecting(ref mut buf) = self.bom {
            while idx < chunk.len() {
                buf.push(chunk[idx]);
                idx += 1;
                if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0xFE {
                    let leftover = buf.split_off(2);
                    self.bom = BomState::Utf16 {
                        little_endian: true,
                        pending_byte: None,
                        pending_high_surrogate: None,
                    };
                    self.feed_utf16(&leftover, out);
                    break;
                }
                if buf.len() >= 2 && buf[0] == 0xFE && buf[1] == 0xFF {
                    let leftover = buf.split_off(2);
                    self.bom = BomState::Utf16 {
                        little_endian: false,
                        pending_byte: None,
                        pending_high_surrogate: None,
                    };
                    self.feed_utf16(&leftover, out);
                    break;
                }
                if buf.len() >= 3 && buf[0] == 0xEF && buf[1] == 0xBB && buf[2] == 0xBF {
                    let leftover = buf.split_off(3);
                    self.bom = BomState::Utf8;
                    self.feed_utf8_bytes(&leftover, out);
                    break;
                }
                let decided_utf8 = (buf.len() == 1 && !matches!(buf[0], 0xFF | 0xFE | 0xEF))
                    || (buf.len() == 2 && buf[0] == 0xEF && buf[1] != 0xBB)
                    || buf.len() >= 3;
                if decided_utf8 {
                    let initial = std::mem::take(buf);
                    self.bom = BomState::Utf8;
                    self.feed_utf8_bytes(&initial, out);
                    break;
                }
            }
        }

        let rest = &chunk[idx..];
        if rest.is_empty() {
            return;
        }
        match self.bom {
            BomState::Detecting(_) => {}
            BomState::Utf8 => self.feed_utf8_bytes(rest, out),
            BomState::Utf16 { .. } => self.feed_utf16(rest, out),
        }
    }

    pub fn finish(mut self, out: &mut Vec<u8>) {
        let pending_bom = match std::mem::replace(&mut self.bom, BomState::Utf8) {
            BomState::Detecting(buf) => Some(buf),
            BomState::Utf16 {
                pending_byte,
                pending_high_surrogate,
                ..
            } => {
                if pending_high_surrogate.is_some() || pending_byte.is_some() {
                    let mut enc = [0u8; 4];
                    let s = '\u{FFFD}'.encode_utf8(&mut enc);
                    self.feed_utf8_bytes(s.as_bytes(), out);
                }
                None
            }
            BomState::Utf8 => None,
        };

        if let Some(buf) = pending_bom {
            if buf.len() == 2 && ((buf[0] == 0xFF && buf[1] == 0xFE) || (buf[0] == 0xFE && buf[1] == 0xFF)) {
                // Empty UTF-16 document with BOM only
            } else {
                self.feed_utf8_bytes(&buf, out);
            }
        }

        if !self.placed {
            match self.state {
                HtmlState::TagOpen | HtmlState::StartTagName | HtmlState::StartTagRest { .. } => {
                    out.extend_from_slice(&self.tags);
                    out.extend_from_slice(&self.held);
                }
                HtmlState::Comment => {
                    out.extend_from_slice(b"-->");
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::CommentEndDash => {
                    out.extend_from_slice(b"->");
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::CommentEnd | HtmlState::CommentEndBang => {
                    out.push(b'>');
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::MarkupDeclStart
                | HtmlState::CommentDash1
                | HtmlState::DoctypeOrDecl { .. }
                | HtmlState::ClosingTag => {
                    out.push(b'>');
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::Data => {
                    out.extend_from_slice(&self.tags);
                }
            }
            self.placed = true;
        }
    }

    fn feed_utf16(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let (little_endian, mut pending_byte, mut pending_hi) = match self.bom {
            BomState::Utf16 {
                little_endian,
                pending_byte,
                pending_high_surrogate,
            } => (little_endian, pending_byte, pending_high_surrogate),
            _ => return,
        };

        let mut decoded = Vec::with_capacity(bytes.len());
        for b in bytes.iter().copied() {
            let Some(first) = pending_byte.take() else {
                pending_byte = Some(b);
                continue;
            };
            let code_unit = if little_endian {
                u16::from_le_bytes([first, b])
            } else {
                u16::from_be_bytes([first, b])
            };
            decode_utf16_unit(code_unit, &mut pending_hi, &mut decoded);
        }

        if let BomState::Utf16 {
            pending_byte: ref mut pb,
            pending_high_surrogate: ref mut ph,
            ..
        } = self.bom
        {
            *pb = pending_byte;
            *ph = pending_hi;
        }

        if !decoded.is_empty() {
            self.feed_utf8_bytes(&decoded, out);
        }
    }

    fn feed_utf8_bytes(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        if self.placed {
            out.extend_from_slice(bytes);
            return;
        }

        for &b in bytes {
            if self.placed {
                out.push(b);
                continue;
            }
            self.step_html_byte(b, out);
        }
    }

    fn step_html_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.state {
            HtmlState::Data => {
                if b == b'<' {
                    self.held.clear();
                    self.held.push(b'<');
                    self.state = HtmlState::TagOpen;
                } else {
                    out.push(b);
                }
            }
            HtmlState::TagOpen => {
                if b == b'!' {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    out.push(b'!');
                    self.state = HtmlState::MarkupDeclStart;
                } else if b == b'/' || b == b'?' {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    out.push(b);
                    self.state = HtmlState::ClosingTag;
                } else if b.is_ascii_alphabetic() {
                    self.held.push(b);
                    self.tag_name.clear();
                    self.tag_name.push(b.to_ascii_lowercase());
                    self.state = HtmlState::StartTagName;
                } else {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    self.state = HtmlState::Data;
                    if b == b'<' {
                        self.held.push(b'<');
                        self.state = HtmlState::TagOpen;
                    } else {
                        out.push(b);
                    }
                }
            }
            HtmlState::ClosingTag => {
                out.push(b);
                if b == b'>' {
                    self.state = HtmlState::Data;
                }
            }
            HtmlState::MarkupDeclStart => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentDash1;
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                } else {
                    self.state = HtmlState::DoctypeOrDecl { quote: None };
                }
            }
            HtmlState::CommentDash1 => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::Comment;
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                } else {
                    self.state = HtmlState::DoctypeOrDecl { quote: None };
                }
            }
            HtmlState::DoctypeOrDecl { ref mut quote } => {
                out.push(b);
                if let Some(q) = *quote {
                    if b == q {
                        *quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    *quote = Some(b);
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                }
            }
            HtmlState::Comment => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentEndDash;
                }
            }
            HtmlState::CommentEndDash => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentEnd;
                } else {
                    self.state = HtmlState::Comment;
                }
            }
            HtmlState::CommentEnd => {
                out.push(b);
                match b {
                    b'>' => self.state = HtmlState::Data,
                    b'!' => self.state = HtmlState::CommentEndBang,
                    b'-' => {}
                    _ => self.state = HtmlState::Comment,
                }
            }
            HtmlState::CommentEndBang => {
                out.push(b);
                match b {
                    b'>' => self.state = HtmlState::Data,
                    b'-' => self.state = HtmlState::CommentEndDash,
                    _ => self.state = HtmlState::Comment,
                }
            }
            HtmlState::StartTagName => {
                self.held.push(b);
                if b == b'>' {
                    self.finish_start_tag(out);
                } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':') {
                    if self.tag_name.len() < 32 {
                        self.tag_name.push(b.to_ascii_lowercase());
                    }
                    self.flush_if_oversized(out);
                } else {
                    self.state = HtmlState::StartTagRest { quote: None };
                    self.flush_if_oversized(out);
                }
            }
            HtmlState::StartTagRest { quote } => {
                self.held.push(b);
                if let Some(q) = quote {
                    if b == q {
                        self.state = HtmlState::StartTagRest { quote: None };
                    }
                    self.flush_if_oversized(out);
                } else if b == b'"' || b == b'\'' {
                    self.state = HtmlState::StartTagRest { quote: Some(b) };
                    self.flush_if_oversized(out);
                } else if b == b'>' {
                    self.finish_start_tag(out);
                } else {
                    self.flush_if_oversized(out);
                }
            }
        }
    }

    fn flush_if_oversized(&mut self, out: &mut Vec<u8>) {
        if self.held.len() >= HELD_MOST {
            out.extend_from_slice(&self.tags);
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        }
    }

    fn finish_start_tag(&mut self, out: &mut Vec<u8>) {
        if self.tag_name.as_slice() == b"html" {
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.state = HtmlState::Data;
        } else if self.tag_name.as_slice() == b"head" {
            out.extend_from_slice(&self.held);
            out.extend_from_slice(&self.tags);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        } else {
            out.extend_from_slice(&self.tags);
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        }
    }
}

fn decode_utf16_unit(unit: u16, pending_hi: &mut Option<u16>, out: &mut Vec<u8>) {
    let mut enc = [0u8; 4];
    if let Some(hi) = pending_hi.take() {
        if (0xDC00..=0xDFFF).contains(&unit) {
            let cp = 0x10000 + ((((hi as u32) - 0xD800) << 10) | ((unit as u32) - 0xDC00));
            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
            out.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
            return;
        }
        out.extend_from_slice('\u{FFFD}'.encode_utf8(&mut enc).as_bytes());
    }

    if (0xD800..=0xDBFF).contains(&unit) {
        *pending_hi = Some(unit);
    } else if (0xDC00..=0xDFFF).contains(&unit) {
        out.extend_from_slice('\u{FFFD}'.encode_utf8(&mut enc).as_bytes());
    } else {
        let ch = char::from_u32(unit as u32).unwrap_or('\u{FFFD}');
        out.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
    }
}

pub fn inject_html_bytes(input: &[u8], tags: &str) -> Vec<u8> {
    let mut injector = HtmlTagInjector::new(tags);
    let mut out = Vec::with_capacity(input.len() + tags.len() + 8);
    injector.push(input, &mut out);
    injector.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_references_once_and_leaves_what_is_not_one() {
        assert_eq!(decode_entities("&#8212;&#x2019;&#X41;&#65 &mdash;&ndash;&hellip;&copy;"), "\u{2014}\u{2019}AA \u{2014}\u{2013}\u{2026}\u{a9}");
        assert_eq!(decode_entities("&amp;lt; &amp;#65; AT&T &bogus; &# &#x; &#99999999999; é&"), "&lt; &#65; AT&T &bogus; &# &#x; &#99999999999; é&");
    }

    #[test]
    fn html_composer_ignores_fake_tags_in_comments_attrs_and_scripts() {
        let raw = concat!(
            "<!DOCTYPE html><!-- <head> <html data-theme=\"light\"> -->",
            "<html data-x=\">\"><head data-y=\">\"><title>T</title></head>",
            "<body><script>const s = \"<head></body><script data-didactum-offline>connect-src 'none'\";</script>",
            "<p>connect-src 'none'</p></body></html>"
        );
        let mut doc = HtmlDocument::from_html(raw);
        doc.ensure_head_and_insert("Fallback", "<meta http-equiv=\"Content-Security-Policy\" content=\"connect-src 'none'\">\n<script data-didactum-offline>boot();</script>");
        doc.apply_appearance(normalize_html_theme("dark"), Some(normalize_skin("neon")), None, None);
        assert!(doc.insert_before_script_attr("data-didactum-offline", "<script>U</script>"));
        assert!(doc.rewrite_csp_connect_src("http://127.0.0.1:9000 https://127.0.0.1:9000"));
        doc.append_to_body("<script>F</script>");
        let out = doc.into_html();

        assert!(out.contains("<html data-x=\">\" data-theme=\"dark\" data-skin=\"classic\">"), "{out}");
        assert!(out.contains("<head data-y=\">\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"connect-src http://127.0.0.1:9000 https://127.0.0.1:9000\">"), "{out}");
        assert!(out.contains("<script>U</script><script data-didactum-offline>boot();</script>"), "{out}");
        assert!(out.contains("const s = \"<head></body><script data-didactum-offline>connect-src 'none'\";"), "{out}");
        assert!(out.contains("<p>connect-src 'none'</p><script>F</script></body>"), "{out}");

        let mut script_first = HtmlDocument::from_html(
            "<html><body><script>const f = \"<script data-didactum-offline>\";</script><script data-didactum-offline>real();</script></body></html>",
        );
        assert!(script_first.insert_before_script_attr("data-didactum-offline", "<script>U</script>"));
        assert!(
            script_first
                .as_str()
                .contains("</script><script>U</script><script data-didactum-offline>real();</script>"),
            "{}",
            script_first.as_str()
        );
    }

    #[test]
    fn ensure_head_and_csp_rewrite_handle_body_only_doctype_and_multiple_csp_meta() {
        let mut doc = HtmlDocument::from_html("<!doctype html>\n<body><p>hi</p></body>");
        doc.ensure_head_and_insert("T", "<meta charset=\"utf-8\">");
        let assembled = doc.into_html();
        assert_eq!(assembled.matches("<!doctype").count(), 1, "{assembled}");
        assert!(assembled.starts_with("<!doctype html>\n<html>\n<head>"), "{assembled}");

        let mut csp_doc = HtmlDocument::from_html(concat!(
            "<html><head>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'self'\">",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"connect-src 'none'\">",
            "</head><body></body></html>"
        ));
        assert!(csp_doc.rewrite_csp_connect_src("http://127.0.0.1:9000"));
        assert!(csp_doc
            .as_str()
            .contains("content=\"connect-src http://127.0.0.1:9000\""), "{}", csp_doc.as_str());
    }

    #[test]
    fn canonical_theme_and_skin_validators_match_contract() {
        assert_eq!(validate_theme(" light "), Some("light"));
        assert_eq!(validate_theme("system"), Some("system"));
        assert_eq!(validate_theme("sepia"), None);
        assert_eq!(normalize_html_theme("system"), None);
        assert_eq!(normalize_html_theme("dark"), Some("dark"));
        assert_eq!(validate_skin(" modern "), Some("modern"));
        assert_eq!(validate_skin("neon"), None);
        assert_eq!(normalize_skin("neon"), "classic");
        assert_eq!(default_skin(), "classic");
    }
}
