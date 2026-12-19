//! The study page a shared lesson becomes on the LAN: the exported Study Kit page with its answers
//! sealed and speaker notes removed, plus the script that follows the presenter's slides.

use std::collections::{BTreeMap, BTreeSet};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use protocol::markup::{
    attr_value, closing_tag_name, comment_end, decode_entities, element_end, find_tag_end,
    is_void_element, parse_attrs, parse_start_tag, push_start_tag, raw_element_bounds, Attr,
    HtmlDocument,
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

const MAX_PULSE_SLIDES: usize = 256;
const MAX_PULSE_CONCEPTS: usize = 64;
const MAX_CONCEPTS_PER_PULSE: usize = 16;
const MAX_CONCEPT_CHARS: usize = 120;

/// Anonymous per-slide comprehension tallies from `/study` followers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlidePulse {
    pub slide_index: usize,
    pub got_it: usize,
    pub lost: usize,
}

/// Aggregated anonymous quiz-miss concept tally from `/study` followers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConceptMiss {
    pub concept: String,
    pub count: usize,
}

/// Aggregated comprehension pulse across `/study` followers (zero PII or answer exposure).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPulseSummary {
    pub got_it: usize,
    pub lost: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slides: Vec<SlidePulse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missed_concepts: Vec<ConceptMiss>,
}

/// Inbound JSON body for `POST /api/cast/study/pulse`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPulseInput {
    #[serde(default)]
    pub slide_index: usize,
    #[serde(default)]
    pub signal: Option<String>,
    #[serde(default)]
    pub missed_concepts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudyPulseSignal {
    GotIt,
    Lost,
}

/// Bounded in-memory pulse accumulator for the currently shared study lesson.
#[derive(Debug, Default)]
pub struct StudyPulseState {
    got_it: usize,
    lost: usize,
    slides: BTreeMap<usize, (usize, usize)>,
    concepts: BTreeMap<String, usize>,
}

impl StudyPulseState {
    pub fn parse_input(input: StudyPulseInput) -> Result<(usize, Option<StudyPulseSignal>, Vec<String>), String> {
        let signal = match input.signal.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "got_it" | "gotit" | "got-it" => Some(StudyPulseSignal::GotIt),
                "lost" | "explain_again" | "explainagain" | "explain-again" => Some(StudyPulseSignal::Lost),
                _ => return Err("invalid pulse signal; expected got_it or lost".to_string()),
            },
        };
        let mut seen = BTreeSet::new();
        let mut concepts = Vec::new();
        for raw in input.missed_concepts {
            let clean: String = raw
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MAX_CONCEPT_CHARS)
                .collect();
            if clean.is_empty() || !seen.insert(clean.clone()) {
                continue;
            }
            concepts.push(clean);
            if concepts.len() >= MAX_CONCEPTS_PER_PULSE {
                break;
            }
        }
        if signal.is_none() && concepts.is_empty() {
            return Err("pulse requires signal or missedConcepts".to_string());
        }
        Ok((input.slide_index, signal, concepts))
    }

    pub fn record(&mut self, slide_index: usize, signal: Option<StudyPulseSignal>, concepts: Vec<String>) {
        if let Some(sig) = signal {
            match sig {
                StudyPulseSignal::GotIt => self.got_it += 1,
                StudyPulseSignal::Lost => self.lost += 1,
            }
            if self.slides.contains_key(&slide_index) || self.slides.len() < MAX_PULSE_SLIDES {
                let entry = self.slides.entry(slide_index).or_insert((0, 0));
                match sig {
                    StudyPulseSignal::GotIt => entry.0 += 1,
                    StudyPulseSignal::Lost => entry.1 += 1,
                }
            }
        }
        for concept in concepts {
            if let Some(count) = self.concepts.get_mut(&concept) {
                *count += 1;
            } else if self.concepts.len() < MAX_PULSE_CONCEPTS {
                self.concepts.insert(concept, 1);
            }
        }
    }

    pub fn clear(&mut self) {
        self.got_it = 0;
        self.lost = 0;
        self.slides.clear();
        self.concepts.clear();
    }

    pub fn summary(&self) -> StudyPulseSummary {
        let slides = self
            .slides
            .iter()
            .map(|(&slide_index, &(got_it, lost))| SlidePulse {
                slide_index,
                got_it,
                lost,
            })
            .collect();
        let mut missed_concepts: Vec<ConceptMiss> = self
            .concepts
            .iter()
            .map(|(concept, &count)| ConceptMiss {
                concept: concept.clone(),
                count,
            })
            .collect();
        missed_concepts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.concept.cmp(&b.concept)));
        StudyPulseSummary {
            got_it: self.got_it,
            lost: self.lost,
            slides,
            missed_concepts,
        }
    }
}

/// The share as `cast_status` reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastStudyStatus {
    pub explainer_id: String,
    pub title: String,
    pub url: String,
    pub qr_svg: String,
    pub followers: usize,
    pub pulse: StudyPulseSummary,
}

/// Puts answers back before the kit mounts, so they are never readable in the page's source.
const UNSEAL: &str = r#"<script data-didactum-unseal>
document.addEventListener('DOMContentLoaded', () => {
  const open = (s) => new TextDecoder().decode(Uint8Array.from(atob(s.trim()), (c) => c.charCodeAt(0)));
  for (const el of document.querySelectorAll('script[data-sealed]')) {
    el.textContent = open(el.textContent);
    el.removeAttribute('data-sealed');
  }
  for (const [sealed, target] of [
    ['data-sealed', 'data-answer'],
    ['data-sealed-traps', 'data-traps'],
    ['data-sealed-steps', 'data-steps'],
  ]) {
    for (const el of document.querySelectorAll(`[${sealed}]`)) {
      el.setAttribute(target, open(el.getAttribute(sealed)));
      el.removeAttribute(sealed);
    }
  }
}, { once: true });
</script>
"#;

const FOLLOW: &str = r#"<a data-didactum-save download aria-label="Save" title="Save" style="position:fixed;top:8px;inset-inline-end:8px;z-index:2147483647;display:flex;padding:8px;color:inherit;opacity:.6"><svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12M7 10l5 5 5-5M5 21h14"/></svg></a>
<style data-didactum-follow-style>
[data-didactum-pulse]{position:fixed;bottom:14px;inset-inline-start:14px;z-index:2147483647;display:inline-flex;align-items:center;gap:6px;padding:4px;border-radius:999px;border:1px solid var(--dk-line,rgba(128,128,128,.28));background:var(--dk-surface,rgba(24,24,27,.92));color:var(--dk-fg,#f4f4f5);box-shadow:0 4px 16px rgba(0,0,0,.18);max-width:calc(100vw - 28px)}
[data-didactum-pulse] button{min-height:36px;padding:0 12px;border:0;border-radius:999px;background:transparent;color:inherit;font:600 13px/1 system-ui,-apple-system,sans-serif;display:inline-flex;align-items:center;gap:6px;cursor:pointer;white-space:nowrap}
[data-didactum-pulse] button:hover{background:color-mix(in srgb,currentColor 10%,transparent)}
[data-didactum-pulse] button:focus-visible{outline:2px solid var(--dk-accent,#2563eb);outline-offset:2px}
[data-didactum-pulse] button[data-pulse="got_it"][aria-pressed="true"]{background:color-mix(in srgb,var(--dk-good,#16a34a) 22%,transparent);color:var(--dk-good,#16a34a)}
[data-didactum-pulse] button[data-pulse="lost"][aria-pressed="true"]{background:color-mix(in srgb,#d97706 22%,transparent);color:#d97706}
@media (pointer:coarse){[data-didactum-pulse] button{min-height:44px;padding:0 14px}}
@media print{[data-didactum-save],[data-didactum-pulse]{display:none!important}}
</style>
<div data-didactum-pulse role="group" aria-label="Slide check-in">
  <button type="button" data-pulse="got_it" aria-pressed="false"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 5 5 9-10"/></svg><span>Got it</span></button>
  <button type="button" data-pulse="lost" aria-pressed="false"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9.2 9a3 3 0 1 1 4.2 2.8c-.9.4-1.4 1.1-1.4 2V15M12 18.6v.1"/></svg><span>Explain again</span></button>
</div>
<script data-didactum-follow>
(() => {
  const auth = location.search.slice(1);
  document.querySelector('[data-didactum-save]').href = '?download=1&' + auth;
  const pill = document.querySelector('[data-didactum-pulse]');
  const buttons = [...pill.querySelectorAll('button[data-pulse]')];
  const slideFromHash = () => {
    const m = /^#(\d+)/.exec(location.hash);
    return m ? Math.max(0, Number(m[1]) - 1) : 0;
  };
  let slideIndex = slideFromHash();
  const setSlide = (next) => {
    if (typeof next === 'number' && Number.isFinite(next) && next >= 0 && next !== slideIndex) {
      slideIndex = Math.floor(next);
      for (const b of buttons) b.setAttribute('aria-pressed', 'false');
    }
  };
  const sendPulse = (payload) => {
    fetch('/api/cast/study/pulse?' + auth, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ slideIndex, ...payload }),
    }).catch(() => {});
  };
  for (const btn of buttons) {
    btn.addEventListener('click', () => {
      if (btn.getAttribute('aria-pressed') === 'true') return;
      for (const b of buttons) b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
      sendPulse({ signal: btn.dataset.pulse });
    });
  }
  addEventListener('hashchange', () => setSlide(slideFromHash()));
  const sdk = window.Didactum;
  const proto = sdk && Object.getPrototypeOf(sdk);
  if (proto && proto !== Object.prototype) {
    const sentConcepts = new Set();
    const emitConcepts = (list) => {
      const fresh = list
        .filter((c) => typeof c === 'string' && c.trim() && !sentConcepts.has(c.trim()))
        .map((c) => c.trim());
      for (const c of fresh) sentConcepts.add(c);
      if (fresh.length) sendPulse({ missedConcepts: fresh });
    };
    if (typeof proto.reportDeckState === 'function') {
      const origDeck = proto.reportDeckState;
      proto.reportDeckState = function (st) {
        if (st && typeof st.slideIndex === 'number') setSlide(st.slideIndex);
        return origDeck.apply(this, arguments);
      };
    }
    if (typeof proto.reportStageContext === 'function') {
      const origCtx = proto.reportStageContext;
      proto.reportStageContext = function (patch) {
        if (patch && Array.isArray(patch.missedConcepts)) {
          if (patch.missedConcepts.length === 0) sentConcepts.clear();
          else emitConcepts(patch.missedConcepts);
        }
        return origCtx.apply(this, arguments);
      };
    }
    if (typeof proto.reportProgress === 'function') {
      const origProg = proto.reportProgress;
      proto.reportProgress = function (p) {
        if (p && p.kind === 'quiz_submit') {
          if (Array.isArray(p.missedConcepts) && p.missedConcepts.length) emitConcepts(p.missedConcepts);
          sentConcepts.clear();
        }
        return origProg.apply(this, arguments);
      };
    }
  }
  const events = new EventSource('/api/cast/events?study=1&' + auth);
  events.addEventListener('deck', (event) => {
    const at = JSON.parse(event.data);
    setSlide(at.slideIndex);
    const hash = '#' + (at.slideIndex + 1) + (at.buildStep ? '.' + at.buildStep : '');
    if (location.hash === hash) dispatchEvent(new HashChangeEvent('hashchange'));
    else location.hash = hash;
  });
  events.addEventListener('lesson', (event) => {
    const next = JSON.parse(event.data).revision;
    if (next && next !== __REVISION__) location.reload();
  });
  events.addEventListener('stop', () => {
    events.close();
    pill.hidden = true;
  });
})();
</script>
"#;

fn sealed_attr_name(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("data-answer") {
        Some("data-sealed")
    } else if name.eq_ignore_ascii_case("data-traps") {
        Some("data-sealed-traps")
    } else if name.eq_ignore_ascii_case("data-steps") {
        Some("data-sealed-steps")
    } else {
        None
    }
}

/// Removes speaker notes and comments, and seals quiz and solve answers, steps, and traps.
pub fn seal_lesson(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    let mut solve_depth = 0usize;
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
            if closing_tag_name(tag).is_some_and(|c| c.eq_ignore_ascii_case("didactum-solve")) {
                solve_depth = solve_depth.saturating_sub(1);
            }
            out.push_str(tag);
            i = tag_end;
            continue;
        };
        let name = raw_name.to_ascii_lowercase();
        let mut attrs = parse_attrs(raw_attrs);
        let has = |attrs: &[Attr], wanted: &str| attrs.iter().any(|a| a.name.eq_ignore_ascii_case(wanted));
        let kit = name.starts_with("didactum-");

        if matches!(name.as_str(), "script" | "style") {
            let (content_end, end) = raw_element_bounds(html, tag_end, &name);
            if !has(&attrs, "data-notes") {
                let is_json = attr_value(&attrs, &["type"])
                    .is_some_and(|t| t.to_ascii_lowercase().contains("json"));
                if name == "script" && solve_depth > 0 && is_json && !has(&attrs, "data-sealed") {
                    let json = html[tag_end..content_end].trim();
                    attrs.push(Attr { name: "data-sealed".to_string(), value: None });
                    push_start_tag(&mut out, &name, &attrs);
                    out.push_str(&STANDARD.encode(json));
                    out.push_str("</script>");
                } else {
                    out.push_str(&html[start..end]);
                }
            }
            i = end;
        } else if name == "didactum-quiz" {
            let (content_end, end) = raw_element_bounds(html, tag_end, &name);
            let sealed = seal_quiz(&attrs, &html[tag_end..content_end]);
            attrs.retain(|a| !["data-questions", "questions"].iter().any(|q| a.name.eq_ignore_ascii_case(q)));
            push_start_tag(&mut out, &name, &attrs);
            out.push_str(&format!(
                "<script type=\"application/json\" data-sealed>{sealed}</script></didactum-quiz>"
            ));
            i = end;
        } else if has(&attrs, "data-notes") && !kit {
            i = if self_closing || is_void_element(&name) {
                tag_end
            } else {
                element_end(html, tag_end, &name)
            };
        } else if (kit || solve_depth > 0)
            && (has(&attrs, "data-answer")
                || has(&attrs, "data-traps")
                || has(&attrs, "data-steps")
                || has(&attrs, "data-notes"))
        {
            for attr in &mut attrs {
                if let Some(sealed_name) = sealed_attr_name(&attr.name) {
                    let answer = decode_entities(attr.value.as_deref().unwrap_or(""));
                    attr.name = sealed_name.to_string();
                    attr.value = Some(STANDARD.encode(answer));
                }
            }
            attrs.retain(|a| !a.name.eq_ignore_ascii_case("data-notes"));
            push_start_tag(&mut out, &name, &attrs);
            if name == "didactum-solve" && !self_closing {
                solve_depth += 1;
            }
            i = tag_end;
        } else {
            if name == "didactum-solve" && !self_closing {
                solve_depth += 1;
            }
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

/// Adds the unsealing script to an exported page, ahead of the kit.
pub fn with_unseal(exported: &str) -> String {
    let mut doc = HtmlDocument::from_html(exported);
    doc.insert_before_script_attr("data-didactum-offline", UNSEAL);
    doc.into_html()
}

/// The page served to a follower: it may talk to `host` (this server) and nothing else.
/// `None` when `host` is not a plain `name:port`, since it is written into the page's policy.
pub fn live_page(share: &StudyShare, host: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']');
    if host.is_empty() || !host.chars().all(plain) {
        return None;
    }
    let mut doc = HtmlDocument::from_html(&share.page);
    doc.rewrite_csp_connect_src(&format!("http://{host} https://{host}"));
    let follow = FOLLOW.replace("__REVISION__", &share.revision.to_string());
    doc.append_to_body(&follow);
    Some(doc.into_html())
}
