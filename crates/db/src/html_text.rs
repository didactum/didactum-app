use protocol::markup::{comment_end, decode_entity, find_closing_raw_tag_positions, find_tag_end};
use protocol::text::collapse_whitespace;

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

/// Element names that mean markup in a chat message. Anything else after `<` (`a<b`, `Vec<T>`)
/// is prose and stays.
const CHAT_HTML_TAGS: &[&str] = &[
    "a", "article", "aside", "audio", "b", "blockquote", "body", "br", "button", "canvas", "circle",
    "code", "dd", "details", "div", "dl", "dt", "em", "figcaption", "figure", "footer", "form",
    "g", "h1", "h2", "h3", "h4", "h5", "h6", "head", "header", "hr", "html", "i", "iframe", "img",
    "input", "label", "li", "line", "link", "main", "mark", "meta", "nav", "ol", "option", "p",
    "path", "pre", "rect", "script", "section", "select", "small", "source", "span", "stage",
    "strong", "style", "sub", "summary", "sup", "svg", "table", "tbody", "td", "template",
    "textarea", "tfoot", "th", "thead", "title", "tr", "u", "ul", "video",
];

/// A chat message as one line of text: boards, drawings, scripts, HTML code fences and tags
/// are dropped, so a past turn never carries a page back into the prompt.
pub(crate) fn chat_plain_text(content: &str) -> String {
    let mut unfenced = String::with_capacity(content.len());
    let mut skipping = false;
    for line in content.lines() {
        let fence = line.trim_start().strip_prefix("```");
        if skipping {
            skipping = fence.is_none();
            continue;
        }
        if let Some(lang) = fence {
            let lang = lang.trim().to_ascii_lowercase();
            if matches!(lang.as_str(), "html" | "svg" | "xml") {
                unfenced.push_str("[code]\n");
                skipping = true;
                continue;
            }
        }
        unfenced.push_str(line);
        unfenced.push('\n');
    }

    let html = unfenced.as_str();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < html.len() {
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            i = comment_end(html, i);
            continue;
        }
        if rest.starts_with('<') {
            let tag_end = find_tag_end(html, i);
            let tag = &html[i + 1..tag_end];
            let closing = tag.starts_with('/');
            let body = tag.trim_start_matches('/');
            let name_len = body
                .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
                .unwrap_or(body.len());
            let name = body[..name_len].to_ascii_lowercase();
            let attrs = body[name_len..].trim_matches(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>');
            // `a<b and c>d` is prose: a plain tag carries `name=value` attributes or nothing.
            let markup = name == "!doctype"
                || name == "stage"
                || name.starts_with("didactum-")
                || (CHAT_HTML_TAGS.contains(&name.as_str())
                    && (attrs.is_empty() || attrs.contains('=')));
            if markup && tag.ends_with('>') && !tag.contains('<') {
                i = tag_end;
                out.push(' ');
                if !closing && matches!(name.as_str(), "script" | "style" | "svg" | "stage" | "template")
                {
                    if name == "stage" {
                        out.push_str("[board] ");
                    }
                    i = find_closing_raw_tag_positions(html, tag_end, &name)
                        .map_or(html.len(), |(_, end)| end);
                }
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    collapse_whitespace(&out)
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
