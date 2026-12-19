use protocol::markup::{comment_end, decode_entity, find_closing_raw_tag_positions, find_tag_end};

/// Extracts searchable plain text from an HTML document.
///
/// Strips comments, `<script>`, `<style>`, `<noscript>`, and `<template>`
/// blocks, inserts spaces at tag boundaries so adjacent block elements do not
/// concatenate words, decodes character references, and normalizes whitespace.
pub fn extract_plain_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len / 2);
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                i = comment_end(html, i);
                push_space(&mut out);
                continue;
            }

            let tag_end = find_tag_end(html, i);
            let tag = &html[i + 1..tag_end];
            let tag = tag.strip_suffix('>').unwrap_or(tag).trim_start();
            let (closing, tag) = match tag.strip_prefix('/') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, tag),
            };
            let name = tag
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");

            if is_word_boundary_tag(name) {
                push_space(&mut out);
            }

            i = tag_end;
            let hidden = ["script", "style", "noscript", "template"]
                .iter()
                .any(|h| name.eq_ignore_ascii_case(h));
            if hidden && !closing {
                match find_closing_raw_tag_positions(html, tag_end, name) {
                    Some((_, close_end)) => {
                        i = close_end;
                        push_space(&mut out);
                    }
                    None => break,
                }
            }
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

fn is_word_boundary_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "p" | "div"
            | "br"
            | "hr"
            | "li"
            | "ul"
            | "ol"
            | "tr"
            | "td"
            | "th"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "aside"
            | "main"
            | "nav"
            | "blockquote"
            | "pre"
            | "title"
            | "figcaption"
            | "dt"
            | "dd"
    )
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
