/// Extracts searchable plain text from an HTML document.
///
/// Strips comments, `<script>`, `<style>`, `<noscript>`, and `<template>`
/// blocks, inserts spaces at tag boundaries so adjacent block elements do not
/// concatenate words, decodes common HTML entities, and normalizes whitespace.
pub fn extract_plain_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len / 2);
    let mut i = 0usize;
    let mut skip_until: Option<&'static [u8]> = None;

    while i < len {
        if let Some(end_tag) = skip_until {
            if bytes[i] == b'<' {
                if let Some(next_i) = match_closing_tag(bytes, i, end_tag) {
                    skip_until = None;
                    push_space(&mut out);
                    i = next_i;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if bytes[i..].starts_with(b"<!--") {
                if let Some(rel) = find_subslice(&bytes[i + 4..], b"-->") {
                    i = i + 4 + rel + 3;
                } else {
                    break;
                }
                push_space(&mut out);
                continue;
            }

            let tag_end = find_tag_end(bytes, i + 1);
            let inner = &bytes[i + 1..tag_end];
            let name = parse_tag_name(inner);

            if !inner.starts_with(b"/") {
                if name.eq_ignore_ascii_case(b"script") {
                    skip_until = Some(b"script");
                } else if name.eq_ignore_ascii_case(b"style") {
                    skip_until = Some(b"style");
                } else if name.eq_ignore_ascii_case(b"noscript") {
                    skip_until = Some(b"noscript");
                } else if name.eq_ignore_ascii_case(b"template") {
                    skip_until = Some(b"template");
                }
            }

            if is_word_boundary_tag(name) {
                push_space(&mut out);
            }

            i = if tag_end < len { tag_end + 1 } else { len };
            continue;
        }

        if bytes[i] == b'&' {
            if let Some((decoded, consumed)) = decode_entity(&html[i..]) {
                if decoded.is_whitespace() {
                    push_space(&mut out);
                } else {
                    out.push(decoded);
                }
                i += consumed;
                continue;
            }
        }

        let ch = html[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            push_space(&mut out);
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }

    out.trim().to_string()
}

fn push_space(out: &mut String) {
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_tag_end(bytes: &[u8], mut i: usize) -> usize {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn parse_tag_name(inner: &[u8]) -> &[u8] {
    let trimmed = trim_ascii_start(inner);
    let rest = trimmed.strip_prefix(b"/").unwrap_or(trimmed);
    let rest = trim_ascii_start(rest);
    let end = rest
        .iter()
        .position(|b| b.is_ascii_whitespace() || *b == b'/')
        .unwrap_or(rest.len());
    &rest[..end]
}

fn trim_ascii_start(mut s: &[u8]) -> &[u8] {
    while let Some((first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn match_closing_tag(bytes: &[u8], start: usize, tag_name: &[u8]) -> Option<usize> {
    if bytes.get(start) != Some(&b'<') || bytes.get(start + 1) != Some(&b'/') {
        return None;
    }
    let after_slash = &bytes[start + 2..];
    if after_slash.len() < tag_name.len() {
        return None;
    }
    if !after_slash[..tag_name.len()].eq_ignore_ascii_case(tag_name) {
        return None;
    }
    let rest = &after_slash[tag_name.len()..];
    let first = rest.first()?;
    if !first.is_ascii_whitespace() && *first != b'>' {
        return None;
    }
    let rel_end = rest.iter().position(|b| *b == b'>')?;
    Some(start + 2 + tag_name.len() + rel_end + 1)
}

fn is_word_boundary_tag(name: &[u8]) -> bool {
    matches!(
        name.to_ascii_lowercase().as_slice(),
        b"p" | b"div"
            | b"br"
            | b"hr"
            | b"li"
            | b"ul"
            | b"ol"
            | b"tr"
            | b"td"
            | b"th"
            | b"h1"
            | b"h2"
            | b"h3"
            | b"h4"
            | b"h5"
            | b"h6"
            | b"section"
            | b"article"
            | b"header"
            | b"footer"
            | b"aside"
            | b"main"
            | b"nav"
            | b"blockquote"
            | b"pre"
            | b"title"
            | b"figcaption"
            | b"dt"
            | b"dd"
    )
}

fn decode_entity(s: &str) -> Option<(char, usize)> {
    let semi = s.as_bytes().iter().take(12).position(|b| *b == b';')?;
    let body = &s[1..semi];
    let ch = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        "hellip" => '\u{2026}',
        "copy" => '\u{00A9}',
        _ if body.starts_with("#x") || body.starts_with("#X") => {
            let code = u32::from_str_radix(&body[2..], 16).ok()?;
            char::from_u32(code)?
        }
        _ if body.starts_with('#') => {
            let code = body[1..].parse::<u32>().ok()?;
            char::from_u32(code)?
        }
        _ => return None,
    };
    Some((ch, semi + 1))
}

#[cfg(test)]
mod tests {
    use super::extract_plain_text;

    #[test]
    fn strips_scripts_styles_comments_and_decodes_entities() {
        let html = r#"<!doctype html>
        <html>
          <head>
            <style>body { color: red; }</style>
            <script>const s = "<p>ignored</p>";</script>
          </head>
          <body>
            <!-- ignored comment -->
            <h1>Newton&apos;s 2nd Law</h1>
            <p>Force = m &times; a &amp; F &lt; 10&#39;s &#x2014; &#65;</p>
            <div>First</div><div>Second</div>
          </body>
        </html>"#;
        let text = extract_plain_text(html);
        assert!(!text.contains("color: red"));
        assert!(!text.contains("ignored"));
        assert!(text.contains("Newton's 2nd Law"));
        assert!(text.contains("F < 10's — A"));
        assert!(text.contains("First Second"));
    }
}
