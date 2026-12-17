//! The small tolerant HTML scanner the sanitizer and the quiz extractor share.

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

pub fn decode_entities(raw: &str) -> String {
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
