//! The study page a shared lesson becomes on the LAN: the exported Study Kit page with its answers
//! sealed and speaker notes removed, plus the script that follows the presenter's slides.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use protocol::markup::{
    find_closing_raw_tag_positions, find_tag_end, parse_attrs, parse_start_tag, Attr,
};
use protocol::quiz::{normalize_question, quiz_items, QuizQuestion};
use serde::{Deserialize, Serialize};

/// The lesson a learner is sharing right now.
#[derive(Debug)]
pub struct StudyShare {
    pub explainer_id: String,
    pub title: String,
    pub filename: String,
    /// Bumped when the page changes, so open copies reload.
    pub revision: u64,
    /// Read-only credential carried by the share link: it opens the study page and nothing else.
    pub key: String,
    /// The offline page, which is also what the live page is made from.
    pub page: String,
}

/// Where the presenter is in the shared deck. Titles and speaker notes stay on the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPosition {
    pub slide_index: usize,
    pub build_step: usize,
}

/// The share as `cast_status` reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastStudyStatus {
    pub explainer_id: String,
    pub title: String,
    pub url: String,
    pub qr_svg: String,
}

/// Elements that never have a closing tag.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
];

/// Puts answers back before the kit mounts, so they are never readable in the page's source.
const UNSEAL: &str = r#"<script data-didactum-unseal>
document.addEventListener('DOMContentLoaded', () => {
  const open = (s) => new TextDecoder().decode(Uint8Array.from(atob(s.trim()), (c) => c.charCodeAt(0)));
  for (const el of document.querySelectorAll('script[data-sealed]')) {
    el.textContent = open(el.textContent);
    el.removeAttribute('data-sealed');
  }
  for (const el of document.querySelectorAll('[data-sealed]')) {
    el.setAttribute('data-answer', open(el.getAttribute('data-sealed')));
    el.removeAttribute('data-sealed');
  }
}, { once: true });
</script>
"#;

const FOLLOW: &str = r#"<a data-didactum-save download aria-label="Save" title="Save" style="position:fixed;top:8px;inset-inline-end:8px;z-index:2147483647;display:flex;padding:8px;color:inherit;opacity:.6"><svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12M7 10l5 5 5-5M5 21h14"/></svg></a>
<script data-didactum-follow>
(() => {
  const auth = location.search.slice(1);
  document.querySelector('[data-didactum-save]').href = '?download=1&' + auth;
  const events = new EventSource('/api/cast/events?study=1&' + auth);
  events.addEventListener('deck', (event) => {
    const at = JSON.parse(event.data);
    const hash = '#' + (at.slideIndex + 1) + (at.buildStep ? '.' + at.buildStep : '');
    if (location.hash === hash) dispatchEvent(new HashChangeEvent('hashchange'));
    else location.hash = hash;
  });
  events.addEventListener('lesson', (event) => {
    const next = JSON.parse(event.data).revision;
    if (next && next !== __REVISION__) location.reload();
  });
  events.addEventListener('stop', () => events.close());
})();
</script>
"#;

/// Removes speaker notes and comments, and seals quiz and solve answers.
pub fn seal_lesson(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while let Some(offset) = html[i..].find('<') {
        let start = i + offset;
        out.push_str(&html[i..start]);
        if html[start..].starts_with("<!--") {
            i = comment_end(html, start);
            continue;
        }
        let tag_end = find_tag_end(html, start);
        let tag = &html[start..tag_end];
        let Some((raw_name, raw_attrs, self_closing)) = parse_start_tag(tag) else {
            out.push_str(tag);
            i = tag_end;
            continue;
        };
        let name = raw_name.to_ascii_lowercase();
        let mut attrs = parse_attrs(raw_attrs);
        let has = |attrs: &[Attr], wanted: &str| attrs.iter().any(|a| a.name.eq_ignore_ascii_case(wanted));
        let kit = name.starts_with("didactum-");

        if matches!(name.as_str(), "script" | "style") {
            let end = find_closing_raw_tag_positions(html, tag_end, &name).map_or(html.len(), |(_, e)| e);
            if !has(&attrs, "data-notes") {
                out.push_str(&html[start..end]);
            }
            i = end;
        } else if name == "didactum-quiz" {
            let (content_end, end) = find_closing_raw_tag_positions(html, tag_end, &name)
                .unwrap_or((html.len(), html.len()));
            let sealed = seal_quiz(&attrs, &html[tag_end..content_end]);
            attrs.retain(|a| !["data-questions", "questions"].iter().any(|q| a.name.eq_ignore_ascii_case(q)));
            push_start_tag(&mut out, &name, &attrs);
            out.push_str(&format!(
                "<script type=\"application/json\" data-sealed>{sealed}</script></didactum-quiz>"
            ));
            i = end;
        } else if has(&attrs, "data-notes") && !kit {
            i = if self_closing || VOID.contains(&name.as_str()) {
                tag_end
            } else {
                element_end(html, tag_end, &name)
            };
        } else if kit && (has(&attrs, "data-answer") || has(&attrs, "data-notes")) {
            for attr in &mut attrs {
                if attr.name.eq_ignore_ascii_case("data-answer") {
                    let answer = protocol::markup::decode_entities(attr.value.as_deref().unwrap_or(""));
                    attr.name = "data-sealed".to_string();
                    attr.value = Some(STANDARD.encode(answer));
                }
            }
            attrs.retain(|a| !a.name.eq_ignore_ascii_case("data-notes"));
            push_start_tag(&mut out, &name, &attrs);
            i = tag_end;
        } else {
            out.push_str(tag);
            i = tag_end;
        }
    }
    out.push_str(&html[i..]);
    out
}

fn seal_quiz(attrs: &[Attr], inner: &str) -> String {
    let questions: Vec<_> = quiz_items(attrs, inner, &mut Vec::new())
        .unwrap_or_default()
        .iter()
        .filter_map(|item| normalize_question(item).ok())
        .map(|q| QuizQuestion::to_json(&q))
        .collect();
    STANDARD.encode(serde_json::Value::Array(questions).to_string())
}

fn push_start_tag(out: &mut String, name: &str, attrs: &[Attr]) {
    out.push('<');
    out.push_str(name);
    for attr in attrs {
        out.push(' ');
        out.push_str(&attr.name);
        if let Some(value) = &attr.value {
            out.push_str("=\"");
            out.push_str(&value.replace('"', "&quot;"));
            out.push('"');
        }
    }
    out.push('>');
}

fn comment_end(html: &str, start: usize) -> usize {
    html[start + 4..].find("-->").map_or(html.len(), |e| start + 4 + e + 3)
}

/// The end of the element opened just before `from`, counting nested elements of the same name.
/// An unclosed element gives up only the text up to the next tag.
fn element_end(html: &str, from: usize, name: &str) -> usize {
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
        if let Some(closing) = tag.strip_prefix("</") {
            let closed = closing.trim_end_matches('>').trim();
            if closed.eq_ignore_ascii_case(name) {
                depth -= 1;
                if depth == 0 {
                    return tag_end;
                }
            }
        } else if let Some((inner, _, self_closing)) = parse_start_tag(tag) {
            let inner = inner.to_ascii_lowercase();
            if matches!(inner.as_str(), "script" | "style") {
                i = find_closing_raw_tag_positions(html, tag_end, &inner).map_or(html.len(), |(_, e)| e);
                continue;
            }
            if inner == name && !self_closing {
                depth += 1;
            }
        }
        i = tag_end;
    }
    html[from..].find('<').map_or(html.len(), |o| from + o)
}

/// Adds the unsealing script to an exported page, ahead of the kit.
pub fn with_unseal(exported: &str) -> String {
    match exported.find("<script data-didactum-offline>") {
        Some(at) => format!("{}{UNSEAL}{}", &exported[..at], &exported[at..]),
        None => exported.to_string(),
    }
}

/// The page served to a follower: it may talk to `host` (this server) and nothing else.
/// `None` when `host` is not a plain `name:port`, since it is written into the page's policy.
pub fn live_page(share: &StudyShare, host: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']');
    if host.is_empty() || !host.chars().all(plain) {
        return None;
    }
    let page = share.page.replacen(
        "connect-src 'none'",
        &format!("connect-src http://{host} https://{host}"),
        1,
    );
    let follow = FOLLOW.replace("__REVISION__", &share.revision.to_string());
    let at = page.rfind("</body>").unwrap_or(page.len());
    Some(format!("{}{follow}{}", &page[..at], &page[at..]))
}
