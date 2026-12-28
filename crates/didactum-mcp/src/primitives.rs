//! MCP Primitives: Resources, Resource Templates, Prompts, and the `ui://didactum/sheet/preview`
//! read-only handoff card HTML renderer.

use rmcp::model::{
    GetPromptResult, Prompt, PromptArgument, PromptMessage, Resource, ResourceTemplate, Role,
};
use serde_json::{Map, Value};
use stage::page::escape_html;
use stage::{registry, Registry, Senses};

use crate::backend::SheetSnapshot;
use crate::pedagogy::UNIFIED_INSTRUCTIONS;
use crate::tools::ReadView;

pub const SHEET_PREVIEW_URI: &str = "ui://didactum/sheet/preview";
pub const STUDY_STATS_URI: &str = "didactum://study/stats";
pub const STUDY_DUE_CARDS_URI: &str = "didactum://study/due-cards";
pub const STUDY_MISCONCEPTIONS_URI: &str = "didactum://study/misconceptions";
pub const STUDY_SYLLABUS_URI: &str = "didactum://study/syllabus";
pub const STUDY_CONVERSATIONS_URI: &str = "didactum://study/conversations";

/// Static study/preview resources advertised by `resources/list`.
pub fn static_resources() -> Vec<Resource> {
    let mut items = vec![
        Resource::new(STUDY_STATS_URI, "study-stats")
            .with_title("Study Stats")
            .with_description("Totals: lessons, flashcards, due cards, open misconceptions, and mastery.")
            .with_mime_type("application/json"),
        Resource::new(STUDY_DUE_CARDS_URI, "study-due-cards")
            .with_title("Due Flashcards")
            .with_description("Flashcards due for review (spoiler-stripped: fronts and hints only).")
            .with_mime_type("application/json"),
        Resource::new(STUDY_MISCONCEPTIONS_URI, "study-misconceptions")
            .with_title("Open Misconceptions")
            .with_description("Unresolved wrong beliefs to diagnose (corrections withheld).")
            .with_mime_type("application/json"),
        Resource::new(STUDY_SYLLABUS_URI, "study-syllabus")
            .with_title("Syllabus Coverage")
            .with_description("Covered subjects, topics, and mastery across the learner's syllabus.")
            .with_mime_type("application/json"),
        Resource::new(STUDY_CONVERSATIONS_URI, "study-conversations")
            .with_title("Tutor Conversations")
            .with_description("Recent tutor conversations, most recent first.")
            .with_mime_type("application/json"),
        Resource::new(SHEET_PREVIEW_URI, "sheet-preview")
            .with_title("Didactum Living Sheet Preview")
            .with_description("Read-only handoff preview card of the active Living Sheet with an 'Open in Didactum' deep link (zero external CDN URLs).")
            .with_mime_type("text/html"),
    ];

    for card in registry().cards(Senses::ALL) {
        items.push(
            Resource::new(format!("didactum://forms/{}", card.id), format!("form-{}", card.id))
                .with_title(format!("Stage @{}", card.id))
                .with_description(card.when_to_use)
                .with_mime_type("text/plain"),
        );
    }

    items
}

/// Resource templates advertised by `resources/templates/list`.
pub fn resource_templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new("didactum://sheet/{id}/log", "sheet-log")
            .with_title("Living Sheet Delta Log")
            .with_description("Pre-reveal-safe StageDelta log and text summary for a specific Living Sheet id.")
            .with_mime_type("application/json"),
        ResourceTemplate::new("didactum://forms/{id}", "stage-form-card")
            .with_title("Stage Form Reference Card")
            .with_description("Full syntax guide and working example for one registered Stage @form.")
            .with_mime_type("text/plain"),
    ]
}

/// Maps a static `didactum://study/*` URI to its corresponding `ReadView`.
pub fn study_uri_to_view(uri: &str) -> Option<ReadView> {
    match uri {
        STUDY_STATS_URI => Some(ReadView::Stats),
        STUDY_DUE_CARDS_URI => Some(ReadView::DueCards),
        STUDY_MISCONCEPTIONS_URI => Some(ReadView::Misconceptions),
        STUDY_SYLLABUS_URI => Some(ReadView::Syllabus),
        STUDY_CONVERSATIONS_URI => Some(ReadView::Conversations),
        _ => None,
    }
}

/// Resolves a `didactum://forms/{id}` resource into full card text.
pub fn read_form_resource(form_id: &str) -> Result<String, String> {
    let reg = registry();
    let form = reg
        .get(form_id)
        .ok_or_else(|| format!("unknown Stage form '{form_id}'"))?;
    Ok(Registry::card_text(form.card()))
}

/// Renders the self-contained read-only handoff card HTML for `ui://didactum/sheet/preview`
/// (zero external URLs, strict pre-reveal safety, prominent "Open in Didactum" button).
pub fn render_sheet_preview_html(snapshot: Option<&SheetSnapshot>) -> String {
    let (sheet_id, title, rev, forms_badge, summary) = match snapshot {
        Some(snap) => (
            snap.sheet_id.as_str(),
            snap.title.as_str(),
            snap.rev,
            snap.forms_used.join(" · "),
            snap.text_summary.as_str(),
        ),
        None => (
            "latest",
            "No Living Sheet yet",
            0,
            "board".to_string(),
            "Call `express` to draw, sound, feel, or simulate an idea on the Living Sheet.",
        ),
    };

    let open_href = format!("didactum://open?sheet={}", url_encode_component(sheet_id));
    let safe_title = escape_html(title);
    let safe_id = escape_html(sheet_id);
    let safe_forms = escape_html(&forms_badge);
    let safe_summary = escape_html(summary.trim());

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>{safe_title} — Didactum Living Sheet</title>
<style>
  :root {{ color-scheme: dark; }}
  body {{
    margin: 0; padding: 20px; background: #0b1118; color: #f1f5f9;
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", Helvetica, Arial, sans-serif;
  }}
  .card {{
    max-width: 640px; margin: 0 auto; background: #141e29; border: 1px solid #2d4054;
    border-radius: 14px; padding: 20px 22px; box-shadow: 0 10px 30px rgba(0,0,0,0.35);
  }}
  .head {{ display: flex; justify-content: space-between; align-items: baseline; gap: 12px; }}
  h1 {{ margin: 0; font-size: 18px; line-height: 1.3; }}
  .meta {{ color: #9fb3c8; font-size: 12px; margin-top: 4px; }}
  .pill {{
    display: inline-block; padding: 3px 8px; border-radius: 999px; font-size: 11px;
    background: #1f3042; color: #93c5fd; border: 1px solid #3b5570;
  }}
  pre {{
    margin: 14px 0 18px; padding: 12px; background: #0e1620; border: 1px solid #253647;
    border-radius: 8px; color: #dbe7f3; font-size: 12px; line-height: 1.45;
    white-space: pre-wrap; overflow-x: auto;
  }}
  .actions {{ display: flex; justify-content: space-between; align-items: center; gap: 12px; }}
  .note {{ color: #94a3b8; font-size: 12px; }}
  a.btn {{
    display: inline-block; padding: 9px 16px; border-radius: 8px; background: #38bdf8;
    color: #0b1118; font-weight: 600; font-size: 13px; text-decoration: none;
  }}
  a.btn:hover {{ background: #7dd3fc; }}
</style>
</head>
<body>
  <article class="card" data-sheet-id="{safe_id}" data-rev="{rev}" data-readonly="true">
    <div class="head">
      <div>
        <h1>{safe_title}</h1>
        <div class="meta">sheet: <code>{safe_id}</code> · rev {rev} · read-only preview</div>
      </div>
      <span class="pill">{safe_forms}</span>
    </div>
    <pre>{safe_summary}</pre>
    <div class="actions">
      <span class="note">Interactive handles, sound, and haptics run natively in Didactum.</span>
      <a class="btn" href="{open_href}">Open in Didactum</a>
    </div>
  </article>
</body>
</html>"##
    )
}

fn url_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

/// The 4 canonical MCP prompts advertised by `prompts/list`.
pub fn list_prompts() -> Vec<Prompt> {
    vec![
        Prompt::new(
            "living_sheet",
            Some("Teach a concept using an interactive multi-sensory Living Sheet with a prediction or misconception hunt."),
            Some(vec![
                PromptArgument::new("topic")
                    .with_description("Concept or question to build a Living Sheet around.")
                    .with_required(false),
            ]),
        )
        .with_title("Living Sheet Lesson"),
        Prompt::new(
            "socratic_tutor",
            Some("Teach from the learner's study history without giving answers away."),
            None,
        )
        .with_title("Socratic Tutor"),
        Prompt::new(
            "diagnose_misconception",
            Some("Probe one open misconception with a targeted prediction or lie-hunt before revealing."),
            Some(vec![
                PromptArgument::new("concept")
                    .with_description("Concept to probe; defaults to the most repeated open misconception.")
                    .with_required(false),
            ]),
        )
        .with_title("Diagnose Misconception"),
        Prompt::new(
            "quiz_me",
            Some("Quiz the learner on due flashcards one question at a time without leaking card backs."),
            Some(vec![
                PromptArgument::new("subject")
                    .with_description("Optional subject filter for due flashcards.")
                    .with_required(false),
            ]),
        )
        .with_title("Quiz Me"),
    ]
}

/// Renders one of the 4 canonical prompts (`living_sheet`, `socratic_tutor`,
/// `diagnose_misconception`, `quiz_me`).
pub fn get_prompt(name: &str, args: Option<&Map<String, Value>>) -> Result<GetPromptResult, String> {
    let arg_str = |key: &str| -> Option<String> {
        args?.get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let (description, body) = match name {
        "living_sheet" => {
            let topic = arg_str("topic").unwrap_or_else(|| "the learner's current question".into());
            (
                "Interactive multi-sensory Living Sheet lesson",
                format!(
                    "{UNIFIED_INSTRUCTIONS}\n\n\
                     Create a concise, multi-sensory Living Sheet for {topic} using `express`. \
                     Include one real commitment step (a `beat wait:` prediction or `mark ID lie`) and keep chat leak-free until the learner acts."
                ),
            )
        }
        "socratic_tutor" => (
            "Socratic tutoring grounded in learner memory",
            format!(
                "{UNIFIED_INSTRUCTIONS}\n\n\
                 Call `read(view=\"stats\")` and `read(view=\"misconceptions\")`, pick the single highest-leverage concept to work on, \
                 and open with one concise diagnostic question."
            ),
        ),
        "diagnose_misconception" => {
            let target = arg_str("concept")
                .map(|c| format!("the concept \"{c}\""))
                .unwrap_or_else(|| "the learner's most repeated open misconception".into());
            (
                "Diagnostic misconception hunt",
                format!(
                    "{UNIFIED_INSTRUCTIONS}\n\n\
                     Call `read(view=\"misconceptions\")` and focus on {target}. \
                     Design a Living Sheet lie-hunt or prediction that exposes what the learner believes, wait for their move, \
                     and log the outcome with `record(kind=\"mastery\", ...)`."
                ),
            )
        }
        "quiz_me" => {
            let subject_clause = arg_str("subject")
                .map(|s| format!(" filtered to subject \"{s}\""))
                .unwrap_or_default();
            (
                "Due flashcard retrieval practice",
                format!(
                    "{UNIFIED_INSTRUCTIONS}\n\n\
                     Call `read(view=\"due_cards\")`{subject_clause}. \
                     Present the front of ONE card at a time, wait for the learner's attempt, give a hint if they miss, \
                     and never leak or fabricate withheld backs."
                ),
            )
        }
        other => return Err(format!("unknown prompt '{other}'")),
    };

    Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, body)])
        .with_description(description))
}
