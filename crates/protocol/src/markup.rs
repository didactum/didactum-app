//! The one tolerant HTML scanner, entity decoder and code-fence stripper: lesson sanitizing, quiz
//! extraction, search indexing and LAN Study sealing all read markup through here.

use serde_json::Value;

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

#[cfg(test)]
mod tests {
    use super::decode_entities;

    #[test]
    fn decodes_references_once_and_leaves_what_is_not_one() {
        assert_eq!(decode_entities("&#8212;&#x2019;&#X41;&#65 &mdash;&ndash;&hellip;&copy;"), "\u{2014}\u{2019}AA \u{2014}\u{2013}\u{2026}\u{a9}");
        assert_eq!(decode_entities("&amp;lt; &amp;#65; AT&T &bogus; &# &#x; &#99999999999; é&"), "&lt; &#65; AT&T &bogus; &# &#x; &#99999999999; é&");
    }
}
