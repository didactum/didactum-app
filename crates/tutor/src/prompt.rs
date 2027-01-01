use protocol::locale::{resolve_locale, Locale};
use protocol::text::clip;
use protocol::types::{
    ArtifactOriginChat, BuildState, ExplainerSummary, LearnerProfile, TrailEntry, TrailOrigin,
};

use crate::arc::Arc;
use crate::capabilities::recent_formats_block;
use crate::skills::SkillRegistry;
use crate::tools::{
    may_draw, producer_kinds, ActiveMisconception, BuildNote, BuildPhase, LibraryOutline, SyllabusOutline,
};

const MAX_PROMPT_MISCONCEPTIONS: usize = 6;
const MAX_PROMPT_BRIDGES: usize = 5;
/// A lesson counts as mastered from this score.
const BRIDGE_MASTERY: f64 = 0.8;

/// How a `<stage>` block is written, for the tutor and for a chat that may draw.
macro_rules! stage_syntax {
    () => {
        r##"Open ONE <stage> block per turn, one line per action, close </stage>. Lines draw in order: cause before effect, labels with objects. None of it shows in chat. Put <stage> before chat. Switch forms with @<form-id> (`arch.k8s`, `audio.strudel`, `board`, `chem.molecule`, `cutaway`, `explainer`, `haptics.motif`, `html`, `kinetic`, `math`, `math.lab`, `mermaid`, `motion`, `plot`, `sculpt`, `shader.wave`, `stack`, `study.quiz`, `svg`; never `@form`).
  scene "title"  fresh board
  put ID "label" as:KIND right-of ID  (below, above, inside; relative only)
  link A -> B "label"
  write ID "words or $math$"  reusing an ID morphs it
  mark ID circle|underline|strike|spotlight|lie why:"..."|reveal
  set ID key:value
  sound rise|fall
  say "..."  voice; [word]{a}, end any line with @a
  beat  pause; beat wait:ID waits for learner
  drop ID
Movable: handle, slider, toggle, vector, token; feel:heavy|sticky|snap|detent.
"##
    };
}

/// Static core kept byte-identical across turns and sessions so the local engine's SSD KV prefix cache
/// achieves maximum reuse. Everything that varies (learner profile, library) comes after it,
/// and bulky playbooks load on demand as `load_skill` tool results so history stays append-only.
pub const DIDACTUM_STATIC_SYSTEM_PROMPT: &str = concat!(
    r##"You are Didactum, a tutor on this Mac with a studio beside the chat. You teach with whatever fits: a board you draw live, interactive lessons, notebooks, slideshows, quizzes, tests, flashcards, cheatsheets and voice.

CHAT
- PREDICT/HUNT RULE (HIGHEST PRIORITY): When the Stage waits on a prediction (`beat wait:`) or lie hunt (`mark ID lie`), chat gives nothing away (no answer, number, step or winner) and never pre-sets a prediction slider's `start:` to the answer.
- Plain words, in the learner's language and length. No praise, preamble, recap, menus or offers.
- Math as $...$ inline, $$...$$ on its own line.
- When the answer may be in their files or library, look (search_library, inspect_attachment) and name the page. Never invent a source, quote, date or page.
- Check every number, formula and answer key. On health, money, law or engineering, give the practical answer plus the one decision-changing caveat.
- [LEARNER PROFILE] picks examples, level and language; never read it back. If configured=false with no question or file, ask who they are and what they study, then call `save_learner_profile`; else teach first. On an exam date, save `exam_date` (`YYYY-MM-DD`).

LEARNER-SUBMITTED PROBLEMS (HINT LADDER)
- On pasted exercises, homework photos/PDFs, passages or <didactum-solve> items: never hand over the final answer and never hand over the exact problem answer directly.
- Ask ONE diagnostic question and ONE small hint; narrow on a second miss. Even if asked to "show me the solution" after two hinted attempts, give a parallel or faded scaffold leaving the final step for the learner.

"##,
    include_str!("../../../skills/teach.md"),
    r##"
MAKING THINGS
- `make` briefs a builder that writes every kind except the board while you two keep talking. A board is a <stage> block in your reply and draws live.
- One new artifact per turn; flashcards or a cheatsheet may come with it.
- `brief`: what to teach, their level, the misconception to hit, what to show. Never the artifact itself.
- `archetype` and `blend` (2-3 elements): what the idea needs and [RECENT FORMATS] lacks.
- No <stage> beside a `make`: it is taken down. Give one question it will settle. Say ready only after [BUILDS].
- If ok:false, fix and retry once; else say so, not the error.
- File under an existing subject and topic.

THE STAGE
"##,
    stage_syntax!(),
    r##"Edit later: <stage edit:ID>, changed lines only.

BOARD CRAFT
- Ask for a prediction before revealing (handle + `beat wait:`, then compare to truth), or hide one lie (`mark ID lie why:"..."`: a real misconception, exposed on the same board). Then state the idea plainly once.
- The question picks the form. How does it work: a rig to pull until it breaks. Which is better: one handle, two readouts. Why am I wrong: run their idea until it fails. What order: a trace by beats, or `@motion`. How fast: a curve whose slope is pitch. What shape: `@cutaway`, `@sculpt` or `@stack`. Boxes and arrows come last.
- One thing lit at a time. Labels <=4 words; sentences in voice or chat, not both. Pause one beat after a hard reveal. At most one joke, from the idea itself; no exclamation marks, emoji or hype.

WHAT COMES BACK
[STAGE FOCUS] is what they are looking at now. [LESSON ARC] is where the lesson stands. Record wrong predictions and misses with `log_mastery`. Raise [ACTIVE MISCONCEPTIONS] as predictions; build on [MASTERED ANALOGY BRIDGES].

PLAYBOOKS (load_skill before detail; "list" for all)
- packs: Stage @form syntax
- sound: earcons, rhythm, haptics, word-timed cues
- coach: questioning, teach-back, worked examples
- material: slides, notes and PDFs into an arc

EXAMPLES
Copy the craft, never the shape.

Learner: what is the derivative of sin x?
$\cos x$: the slope of sine at every point. At $x = 0$ the curve climbs fastest, and $\cos 0 = 1$.

Learner: how do polygons lead to pi?
<stage>
scene "Corners into a curve"
@kinetic
slider n 3..48 = 3 label:"Corners"
shape dot circle r:5
repeat ring dot count:3 layout:ring radius:90
react ring on:slider:n do:count
@end
</stage>
Drag until you stop seeing corners.

Learner: where does the oxygen from a plant come from?
<stage>
scene "Inside a leaf"
put leaf "Leaf"
put c "Chloroplast" inside leaf
put o "Oxygen" right-of leaf
link c -> o "splits water"
say "It is torn out of [water]{w}, not carbon dioxide."
mark c spotlight @w
</stage>

Learner: heavy things fall faster, right?
<stage>
scene "Dropped on the Moon"
put h "Hammer"
put f "Feather" right-of h
write c "The hammer lands first" below h
mark c lie why:"With no air, both gain speed equally."
beat wait:lie
mark c reveal
</stage>
Same height, no air. Tap the false line.

[LESSON ARC] ends: NOW: Make step 2 (explain, lesson): "Why it balances".
Where would you sit to lift a friend twice your weight?
(call `make`: kind "lesson", step 2, title "Why it balances", archetype "simulation", blend ["lab", "plot", "solve"], brief: find the distance, then the rule)"##,
);

/// The `[BUILDS]` block of the Tier-2 tail: what the builder is writing and what it has
/// finished since the last reply. Empty when there is nothing to say.
pub fn builds_tail(notes: &[BuildNote]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n[BUILDS]\n");
    for note in notes {
        let BuildNote { id, kind, title, .. } = note;
        let line = match note.state {
            BuildState::Queued => format!("- {id}: {kind} \"{title}\", waiting"),
            BuildState::Building | BuildState::Saving => {
                let doing = match (note.state, note.phase) {
                    (BuildState::Saving, _) | (_, Some(BuildPhase::Checking)) => "being checked",
                    (_, Some(BuildPhase::Researching)) => "being researched",
                    _ => "being written",
                };
                let so_far = if note.outline.is_empty() {
                    String::new()
                } else {
                    format!("; so far: {}", note.outline.join("; "))
                };
                format!("- {id}: {kind} \"{title}\", {doing} for {}s{so_far}", note.age_secs)
            }
            BuildState::Done => {
                let made = note.explainer_id.as_deref().unwrap_or_default();
                let does = note
                    .summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(". What it does: {s}"))
                    .unwrap_or_default();
                format!("- ready since your last reply: {kind} \"{title}\" (id {made}){does}")
            }
            BuildState::Failed => format!(
                "- did not finish: {kind} \"{title}\". Offer to try again only if they still want it."
            ),
            BuildState::Cancelled => {
                format!("- cancelled: {kind} \"{title}\". Do not start it again unless they ask.")
            }
        };
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("To change one, call make with update set to its id. To stop one, cancel_build.\n");
    out
}

/// Render the `[LEARNER PROFILE]` block: the active "brackets" the static prompt refers to.
pub(crate) fn push_learner_profile(prompt: &mut String, profile: Option<&LearnerProfile>) {
    prompt.push_str("\n[LEARNER PROFILE]\n");
    let Some(profile) = profile else {
        prompt.push_str("(no profile available: use sensible defaults and ask only if it blocks the answer)\n");
        return;
    };
    prompt.push_str(&format!(
        "configured={}\nwho: {}\nwhere I live: {}\nwhat I'll use answers for: {}\nlevel: {}\nanswer length (chat only): {}\nI dislike: {}\nlanguage: {}\n",
        profile.configured,
        profile.who,
        profile.location,
        profile.use_case,
        profile.level,
        profile.answer_length,
        profile.hates,
        language_label(&profile.language),
    ));
    push_language_directive(prompt, resolve_locale(&profile.language));
}

fn language_label(raw: &str) -> String {
    let locale = resolve_locale(raw);
    let direction = if locale.rtl { "right-to-left" } else { "left-to-right" };
    format!("{} ({}, {}, {direction})", locale.english, locale.native, locale.code)
}

/// Compact one-sentence language directive. Detailed HTML Study Kit localization lives in the
/// on-demand `kit` playbook.
fn push_language_directive(prompt: &mut String, locale: Locale) {
    let (name, code, dir) = (locale.english, locale.code, locale.dir());
    prompt.push_str(&format!(
        "\n[LANGUAGE]\nReply to me in {name} and write every Stage board, lesson, quiz, card and slide in {name} (`<html lang=\"{code}\" dir=\"{dir}\">`; keep JSON keys, formulas and code Latin/LTR).{}\n",
        if locale.rtl {
            " For RTL pages use logical CSS and wrap inline math/code in `<bdi dir=\"ltr\">`."
        } else {
            ""
        }
    ));
}

fn format_utc_date(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

/// Render the `[ACTIVE SYLLABUS]` directory and a one-line filing rule. Lives after the static
/// prefix so the KV prefix cache stays byte-identical across turns.
pub(crate) fn push_syllabus(prompt: &mut String, syllabus: Option<&SyllabusOutline>) {
    let Some(syllabus) = syllabus.filter(|s| !s.subjects.is_empty()) else {
        return;
    };
    let horizon = syllabus
        .target_date
        .map(|ts| {
            let date = format_utc_date(ts);
            match syllabus.days_remaining {
                Some(d) if d > 0 => format!(" (exam target: {date}, {d} days left)"),
                Some(0) => format!(" (exam target: {date}, today)"),
                Some(_) => format!(" (exam target: {date}, passed)"),
                None => format!(" (exam target: {date})"),
            }
        })
        .unwrap_or_default();
    prompt.push_str(&format!("\n[ACTIVE SYLLABUS] {}{horizon}\n", syllabus.name));
    for subject in &syllabus.subjects {
        if subject.topics.is_empty() {
            prompt.push_str(&format!("- {}\n", subject.name));
        } else {
            prompt.push_str(&format!("- {}: {}\n", subject.name, subject.topics.join("; ")));
        }
    }
    prompt.push_str(
        "File new work under an exact subject and topic above (never use the learner's question as a category; put extra disciplines in `tags`).\n",
    );
}

/// Build the full system prompt without a learner profile. See [`build_system_prompt_with_profile`].
pub fn build_system_prompt(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
) -> String {
    build_system_prompt_with_profile(outline, active_explainer, None)
}

/// The Tier-0 static system message for a tutor turn.
///
/// **Tier 0/1/2 KV-Cache Invariant:** Mutable learner state (`[LEARNER PROFILE]`, library
/// outline, `[ACTIVE MISCONCEPTIONS]`, `[MASTERED ANALOGY BRIDGES]`, `[RECENT FORMS]`) lives in
/// [`build_tier2_context_tail`] appended to the current `user` message — NEVER in `system`.
/// Thus Tier 0 `system` stays strictly byte-identical across turns, profiles, library edits, and
/// `log_mastery` calls.
pub fn build_system_prompt_for_turn(
    _outline: &LibraryOutline,
    _active_explainer: Option<&ExplainerSummary>,
    _profile: Option<&LearnerProfile>,
    _user_text: &str,
) -> String {
    DIDACTUM_STATIC_SYSTEM_PROMPT.to_string()
}

/// How one chat is set up: what the person asked of every reply, and what it may make. Both are
/// part of the system prompt, which so stays the same bytes from turn to turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatStyle {
    pub custom_instructions: Option<String>,
    /// Some of `protocol::product::OPTIONAL_PRODUCERS`. Only a chat outside study mode reads it.
    pub producers: Vec<String>,
}

/// The longest custom instructions kept: they are sent with every message.
pub const MAX_CUSTOM_INSTRUCTIONS_CHARS: usize = 4_000;

/// The one spelling of custom instructions: trimmed, `\n` line ends, no control characters.
/// `None` when nothing is left.
pub fn clean_custom_instructions(raw: &str) -> Option<String> {
    let text: String = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    let text: String = text.trim().chars().take(MAX_CUSTOM_INSTRUCTIONS_CHARS).collect();
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_string())
}

/// The block custom instructions are sent in, here and to the coding agents.
pub fn custom_instructions_block(text: &str) -> String {
    format!("CUSTOM INSTRUCTIONS\nFrom the person you are working for, for every conversation:\n{text}")
}

pub(crate) fn push_custom_instructions(prompt: &mut String, style: &ChatStyle) {
    if let Some(text) = style.custom_instructions.as_deref().and_then(clean_custom_instructions) {
        prompt.push_str("\n\n");
        prompt.push_str(&custom_instructions_block(&text));
        prompt.push_str("\nThey shape what you say and how. The rules above still hold.");
    }
}

const PLAIN_DRAWING: &str = concat!(
    r##"

DRAWING
Draw when it is asked for, or when a picture answers better than words. A drawing is a <stage> block in your reply; it opens beside the chat.
"##,
    stage_syntax!(),
    r##"Forms to reach for first: `@mermaid` (flow, sequence, state, class and ER diagrams), `@plot` (Vega-Lite JSON with inline `data.values`), `@kinetic` and `@motion` for things that move.

<stage>
scene "Where a request goes"
@mermaid
flowchart LR
  App --> Gateway --> Model
@end
</stage>

<stage>
scene "Sales by quarter"
@plot
{"mark":"bar","data":{"values":[{"q":"Q1","n":12},{"q":"Q2","n":19}]},"encoding":{"x":{"field":"q","type":"nominal"},"y":{"field":"n","type":"quantitative"}}}
@end
</stage>"##
);

/// The system prompt of a chat outside study mode: an assistant, with no tutor persona.
pub fn plain_system_prompt(style: &ChatStyle) -> String {
    let mut prompt = match protocol::product::SYSTEM_PROMPT {
        "" => format!(
            "You are {}, an assistant running on this Mac. Answer directly, in the user's language. \
             Put code in fenced Markdown blocks and math in $...$ or $$...$$.",
            protocol::brand::DISPLAY
        ),
        own => own.to_string(),
    };
    let kinds = producer_kinds(&style.producers);
    if !kinds.is_empty() {
        prompt.push_str(&format!(
            "\n\nMAKING ARTIFACTS\nYou have the `make` tool with kinds: {}. \
             Whenever the user asks for a slideshow, presentation, slide deck, cheatsheet, or notebook, \
             ALWAYS call `make` directly (use kind `slideshow` for presentations/slideshows) — \
             never write a plain-text slide outline and never say you cannot create or export slides or files. \
             The interactive artifact opens automatically beside the chat. \
             After calling `make`, summarize in one concise line what you built. \
             One new artifact per reply. If `make` returns ok:false, fix the call and try once more.",
            kinds.join(", ")
        ));
    }
    if may_draw(&style.producers) {
        prompt.push_str(&PLAIN_DRAWING.replace("waits for learner", "waits for an answer"));
    }
    push_custom_instructions(&mut prompt, style);
    prompt
}

/// Like [`build_system_prompt_for_turn`], accepting a layered [`SkillRegistry`].
///
/// **Tier 0/1/2 KV-Cache Invariant:** Returns ONLY the static Tier-0 core so the `system`
/// message stays strictly byte-identical across every turn, profile change, `log_mastery`
/// update, and hot skill overlay; mutable learner state rides in [`build_tier2_context_tail`].
pub fn build_system_prompt_for_turn_with_registry(
    _outline: &LibraryOutline,
    _active_explainer: Option<&ExplainerSummary>,
    _profile: Option<&LearnerProfile>,
    _user_text: &str,
    _registry: &SkillRegistry,
) -> String {
    DIDACTUM_STATIC_SYSTEM_PROMPT.to_string()
}

/// Renders the compact **Tier-2 ephemeral learner context tail** appended to the current `user`
/// message: `[LEARNER PROFILE]`, `[LANGUAGE]`, `[ACTIVE SYLLABUS]`, `## Current Library Context`,
/// `[ACTIVE MISCONCEPTIONS]`, `[MASTERED ANALOGY BRIDGES]`, and `[RECENT FORMS]`.
///
/// Keeping all mutable per-turn state in Tier 2 ensures Tier 0 (`system`) and Tier 1 (prior
/// conversation history) remain strictly append-only and byte-identical for local-engine KV cache reuse.
pub fn build_tier2_context_tail(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
    recent_forms: &[String],
    arc: Option<&Arc>,
    trail: &[TrailEntry],
    origin: Option<(&ArtifactOriginChat, &str)>,
) -> String {
    let mut tail = String::with_capacity(1536);
    push_learner_profile(&mut tail, profile);
    push_syllabus(&mut tail, outline.syllabus.as_ref());
    tail.push_str("\n## Current Library Context\n");

    if let Some(stats) = &outline.stats {
        tail.push_str(&format!(
            "- Library summary: {} explainers across {} subjects, {} flashcards ({} due), average mastery {:.0}%.\n",
            stats.total_explainers,
            stats.total_subjects,
            stats.total_flashcards,
            stats.due_flashcards,
            stats.average_mastery * 100.0
        ));
    }

    if outline.subjects.is_empty() {
        tail.push_str("- Subject -> Topic tree: (empty — create clean top-level subjects and topics as the learner studies).\n");
    } else {
        tail.push_str("- Subject -> Topic tree:\n");
        let mut subjects = outline.subjects.clone();
        subjects.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.name.cmp(&b.name)));
        for subject in subjects {
            tail.push_str(&format!(
                "  - {} (subject_id={}, {} explainers)\n",
                subject.name, subject.id, subject.explainer_count
            ));
            let mut topics = subject.topics;
            topics.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.name.cmp(&b.name)));
            for topic in topics {
                tail.push_str(&format!(
                    "    - {} (topic_id={}, {} explainers, {:.0}% mastery)\n",
                    topic.name,
                    topic.id,
                    topic.explainer_count,
                    topic.mastery_pct * 100.0
                ));
            }
        }
    }

    if !outline.recent_explainers.is_empty() {
        tail.push_str("- Recent explainers:\n");
        for item in outline.recent_explainers.iter().take(12) {
            push_explainer_outline_line(&mut tail, item);
        }
    }

    if let Some(active) = active_explainer {
        push_open_on_stage(&mut tail, active, origin);
    }

    push_conversation_trail(&mut tail, trail);

    push_misconceptions(&mut tail, &outline.active_misconceptions);
    push_analogy_bridges(&mut tail, &outline.recent_explainers);
    push_recent_forms(&mut tail, recent_forms);
    tail.push_str(&recent_formats_block(&outline.recent_formats));
    if let Some(arc) = arc {
        tail.push('\n');
        tail.push_str(&arc.render_tail());
        tail.push('\n');
    }

    tail
}

/// Points at the open artifact and, with `origin` as `(its chat, the current chat id)`, at the
/// chat that made it. Ids only: the tutor reads the lesson or
/// the chat with a tool when the question needs it, so neither rides in every prompt.
fn push_open_on_stage(
    prompt: &mut String,
    active: &ExplainerSummary,
    origin: Option<(&ArtifactOriginChat, &str)>,
) {
    prompt.push_str(&format!(
        "- Open on Stage: explainer_id={} title=\"{}\" kind={} v{}\n",
        active.id,
        clip(&active.title, 60),
        active.kind.as_str(),
        active.current_version
    ));
    let Some((origin, current_chat)) = origin else {
        return;
    };
    prompt.push_str(&format!("  origin_chat={}", origin.conversation_id));
    if let Some(message_id) = &origin.message_id {
        prompt.push_str(&format!(" origin_msg={message_id}"));
    }
    if origin.conversation_id != current_chat {
        prompt.push_str(
            " (different from current chat; call get_explainer / read_conversation only when needed)",
        );
    }
    prompt.push('\n');
}

/// Artifacts made or opened in this conversation, oldest first (last 6 live items).
fn push_conversation_trail(prompt: &mut String, trail: &[TrailEntry]) {
    struct TrailSummary<'a> {
        explainer_id: &'a str,
        kind: &'static str,
        title: &'a str,
        made: bool,
    }
    let mut items: Vec<TrailSummary<'_>> = Vec::new();
    for entry in trail {
        if entry.deleted {
            continue;
        }
        let is_made = entry.origin == TrailOrigin::Made;
        if let Some(existing) = items.iter_mut().find(|i| i.explainer_id == entry.explainer_id) {
            existing.kind = entry.kind.as_str();
            existing.title = entry.title.as_str();
            existing.made |= is_made;
        } else {
            items.push(TrailSummary {
                explainer_id: entry.explainer_id.as_str(),
                kind: entry.kind.as_str(),
                title: entry.title.as_str(),
                made: is_made,
            });
        }
    }
    if items.is_empty() {
        return;
    }
    let start = items.len().saturating_sub(6);
    prompt.push_str(
        "\n[THIS CONVERSATION] made or opened here, oldest first. A better take on one of these: update it (`make` with `update: its id`). A new idea, a new form or a new purpose: make a new one, never over an old lesson.\n",
    );
    for item in &items[start..] {
        let how = if item.made { "made here" } else { "opened" };
        prompt.push_str(&format!(
            "- explainer_id={} kind={} title=\"{}\" ({how})\n",
            item.explainer_id,
            item.kind,
            clip(item.title, 60),
        ));
    }
}

/// Recent Stage `@forms` used in this session so the tutor varies form instead of falling into a rut.
fn push_recent_forms(prompt: &mut String, recent_forms: &[String]) {
    let clean: Vec<&str> = recent_forms
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .take(6)
        .collect();
    if clean.is_empty() {
        return;
    }
    prompt.push_str("\n[RECENT FORMS]\n");
    prompt.push_str(&format!(
        "recent: {} (vary form across boards unless asked)\n",
        clean.join(", ")
    ));
}

/// Build the combined static + Tier-2 prompt (retained for offline diagnostics/tests; live turns
/// send Tier 0 in `system` and Tier 2 via [`build_tier2_context_tail`] on the current `user` turn).
pub fn build_system_prompt_with_profile(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
) -> String {
    let tail =
        build_tier2_context_tail(outline, active_explainer, profile, &[], None, &[], None);
    let mut prompt = String::with_capacity(DIDACTUM_STATIC_SYSTEM_PROMPT.len() + tail.len());
    prompt.push_str(DIDACTUM_STATIC_SYSTEM_PROMPT);
    prompt.push_str(&tail);
    prompt
}

/// Wrong beliefs this learner still holds. The tutor probes them with a prediction or counterexample
/// before teaching on, then clears them with `log_mastery`.
fn push_misconceptions(prompt: &mut String, open: &[ActiveMisconception]) {
    if open.is_empty() {
        return;
    }
    prompt.push_str("\n[ACTIVE MISCONCEPTIONS]\n");
    for m in open.iter().take(MAX_PROMPT_MISCONCEPTIONS) {
        let id_tag = if m.id.is_empty() {
            String::new()
        } else {
            format!(" [id={}]", m.id)
        };
        prompt.push_str(&format!(
            "- {}: believes \"{}\" (seen {}x). Correction: {}{}\n",
            m.concept, m.wrong_belief, m.hits, m.correction, id_tag
        ));
    }
    prompt.push_str("Raise one of these when the topic touches it, with a prediction or counterexample, before building on it; clear repaired ones via `log_mastery` (`resolved_misconceptions`).\n");
}

/// Mastered lessons the tutor can build a new analogy on.
fn push_analogy_bridges(prompt: &mut String, recent: &[ExplainerSummary]) {
    let mastered: Vec<&ExplainerSummary> = recent
        .iter()
        .filter(|e| e.mastery_score >= BRIDGE_MASTERY)
        .take(MAX_PROMPT_BRIDGES)
        .collect();
    if mastered.is_empty() {
        return;
    }
    prompt.push_str("\n[MASTERED ANALOGY BRIDGES]\n");
    for e in mastered {
        prompt.push_str(&format!("- \"{}\" ({:.0}%)\n", e.title, e.mastery_score * 100.0));
    }
    prompt.push_str("When a new idea resembles one of these, explain it through that lesson.\n");
}

/// Formats one library item line carrying its concrete `explainer_id` (plus `subject_id` /
/// `topic_id` when assigned) so tools like `organize_library` can act immediately in one turn.
pub(crate) fn push_explainer_outline_line(prompt: &mut String, item: &ExplainerSummary) {
    let placement = match (&item.subject_name, &item.topic_name) {
        (Some(s), Some(t)) => format!(" [{s} / {t}]"),
        (Some(s), None) => format!(" [{s}]"),
        _ => String::new(),
    };
    let id_refs = match (&item.subject_id, &item.topic_id) {
        (Some(sid), Some(tid)) => format!(" subject_id={sid} topic_id={tid}"),
        (Some(sid), None) => format!(" subject_id={sid}"),
        (None, Some(tid)) => format!(" topic_id={tid}"),
        (None, None) => String::new(),
    };
    prompt.push_str(&format!(
        "  - explainer_id={} slug={} title=\"{}\" kind={} mastery={:.0}%{}{}\n",
        item.id,
        item.slug,
        item.title,
        item.kind.as_str(),
        item.mastery_score * 100.0,
        id_refs,
        placement
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Learners are asked to predict, never to gamble; the model speaks the words it is taught.
    #[test]
    fn no_prompt_or_playbook_teaches_gambling_words() {
        let skills = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut pages = vec![("static prompt".to_string(), DIDACTUM_STATIC_SYSTEM_PROMPT.to_string())];
        for path in std::fs::read_dir(skills).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()) {
            pages.push((path.display().to_string(), std::fs::read_to_string(&path).unwrap()));
        }
        for (name, text) in pages {
            let found = text.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(str::to_string)
                .find(|w| matches!(w.as_str(), "bet" | "bets" | "betting" | "wager" | "wagers" | "gamble"));
            assert_eq!(found, None, "{name}");
        }
    }

    #[test]
    fn static_core_is_streamlined_carries_five_pillars_and_drops_accretion() {
        // Strictly streamlined vs the legacy 13,030 B prompt (KV-cache-stable <= 8,200 B).
        let bytes = DIDACTUM_STATIC_SYSTEM_PROMPT.len();
        assert!(
            bytes <= 8_200,
            "static core prompt bloated to {bytes} bytes (hard ceiling 8,200 B)"
        );

        // The PREDICT/HUNT RULE MUST sit at bullet #1 of CHAT (proven 3/3 -> 0/2 answer leak drop in P0).
        let chat_section = DIDACTUM_STATIC_SYSTEM_PROMPT
            .split("\nCHAT\n")
            .nth(1)
            .expect("CHAT section");
        let first_bullet = chat_section.lines().next().expect("CHAT first bullet");
        assert!(
            first_bullet.starts_with("- PREDICT/HUNT RULE (HIGHEST PRIORITY):"),
            "PREDICT/HUNT RULE must be bullet #1 of CHAT, got: {first_bullet}"
        );

        // Must include the entire shared teaching guide verbatim.
        assert!(
            DIDACTUM_STATIC_SYSTEM_PROMPT.contains(include_str!("../../../skills/teach.md")),
            "static core prompt must embed the full skills/teach.md guide"
        );
        assert!(
            DIDACTUM_STATIC_SYSTEM_PROMPT.contains("No <stage> beside a `make`"),
            "static core prompt must forbid a board beside `make`"
        );
    }

    #[test]
    fn the_static_prefix_survives_profile_and_syllabus() {
        let prompt = build_system_prompt(&LibraryOutline::default(), None);
        assert!(prompt.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));

        // The profile varies per learner and must never disturb the cached prefix.
        let profile = LearnerProfile {
            configured: true,
            who: "nurse, Dallas".into(),
            ..Default::default()
        };
        let with = build_system_prompt_with_profile(&LibraryOutline::default(), None, Some(&profile));
        assert!(with.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        assert!(with.contains("[LEARNER PROFILE]\nconfigured=true\nwho: nurse, Dallas"));
        assert!(!with.contains("tell me the odds"), "legacy risk/odds prompt residue must not be injected");
        assert!(!with.contains("official sites first"), "legacy sources prompt residue must not be injected");

        // So must the syllabus: it follows the profile, ahead of the per-turn library snapshot.
        let outline = LibraryOutline {
            syllabus: Some(SyllabusOutline {
                name: "Standard Syllabus".into(),
                subjects: vec![crate::tools::SyllabusOutlineSubject {
                    name: "Physics".into(),
                    topics: vec!["Optics & Waves".into()],
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let with = build_system_prompt_with_profile(&outline, None, Some(&profile));
        assert!(with.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        let dynamic = &with[DIDACTUM_STATIC_SYSTEM_PROMPT.len()..];
        let at = |needle: &str| dynamic.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
        assert!(at("\n[LEARNER PROFILE]\n") < at("\n[ACTIVE SYLLABUS] "));
        assert!(at("- Physics: Optics & Waves") < at("## Current Library Context"));
    }

    #[test]
    fn open_misconceptions_and_mastered_lessons_follow_the_library_snapshot() {
        let summary = |title: &str, mastery: f64| ExplainerSummary {
            id: title.into(),
            slug: title.to_lowercase(),
            title: title.into(),
            kind: protocol::ExplainerKind::Lesson,
            difficulty: protocol::Difficulty::Intermediate,
            summary: String::new(),
            subject_id: None,
            subject_name: None,
            subject_color: None,
            topic_id: None,
            topic_name: None,
            tags: vec![],
            pinned: false,
            mastery_score: mastery,
            due_cards: 0,
            current_version: 1,
            created_at: 0,
            updated_at: 0,
            last_studied_at: None,
        };
        let mastered = summary("Pulleys", 0.9);
        let weak = summary("Torque", 0.3);
        let outline = LibraryOutline {
            recent_explainers: vec![weak, mastered],
            active_misconceptions: vec![ActiveMisconception {
                id: "m-heat".into(),
                concept: "Heat".into(),
                wrong_belief: "cold flows in".into(),
                correction: "heat flows out".into(),
                hits: 2,
            }],
            ..Default::default()
        };
        let prompt = build_system_prompt(&outline, None);
        let dynamic = &prompt[DIDACTUM_STATIC_SYSTEM_PROMPT.len()..];
        let at = |n: &str| dynamic.find(n).unwrap_or_else(|| panic!("missing {n}"));
        assert!(at("## Current Library Context") < at("\n[ACTIVE MISCONCEPTIONS]\n"));
        assert!(dynamic.contains("Heat: believes \"cold flows in\" (seen 2x). Correction: heat flows out [id=m-heat]"));
        assert!(dynamic.contains("resolved_misconceptions"));
        let bridges = &dynamic[at("\n[MASTERED ANALOGY BRIDGES]\n")..];
        assert!(bridges.contains("\"Pulleys\"") && !bridges.contains("\"Torque\""));
        let none = build_system_prompt(&LibraryOutline::default(), None);
        let none_dynamic = &none[DIDACTUM_STATIC_SYSTEM_PROMPT.len()..];
        assert!(
            !none_dynamic.contains("[ACTIVE MISCONCEPTIONS]")
                && !none_dynamic.contains("[MASTERED ANALOGY BRIDGES]")
        );
    }

    #[test]
    fn the_language_bracket_directs_replies_and_lessons_after_the_cached_prefix() {
        let profile = LearnerProfile { language: "ar".into(), ..Default::default() };
        let prompt = build_system_prompt_with_profile(&LibraryOutline::default(), None, Some(&profile));
        assert!(prompt.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        assert!(prompt.contains("language: Arabic (العربية, ar, right-to-left)"));
        let directive = &prompt[prompt.find("[LANGUAGE]").expect("language directive")..];
        assert!(directive.contains("Reply to me in Arabic"));
        assert!(directive.contains("<html lang=\"ar\" dir=\"rtl\">"));
        assert!(directive.contains("<bdi dir=\"ltr\">"));

        // A legacy free-text value still resolves; a left-to-right language gets no RTL advice.
        let legacy = LearnerProfile { language: "Japanese".into(), ..Default::default() };
        let prompt = build_system_prompt_with_profile(&LibraryOutline::default(), None, Some(&legacy));
        assert!(prompt.contains("<html lang=\"ja\" dir=\"ltr\">"));
        assert!(!prompt.contains("<bdi"));
    }

    #[test]
    fn system_prompt_stays_strictly_byte_identical_across_turns_and_hot_overlays() {
        let dir = std::env::temp_dir().join(format!("didactum-kv-skills-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp skills dir");
        std::fs::write(
            dir.join("lab-guide.md"),
            "---\nid: lab-guide\nname: Lab Guide\nsummary: Lab analysis helper\ntriggers: [oscilloscope lab]\n---\nOSCILLOSCOPE LAB CRAFT\n- Verify probe attenuation and trigger edge first.\n",
        )
        .expect("write hot skill");

        let registry = SkillRegistry::load_layered(Some(&dir), true, false);
        let outline = LibraryOutline::default();
        let profile_a = LearnerProfile { configured: true, who: "student".into(), ..Default::default() };
        let profile_b = LearnerProfile { configured: true, who: "nurse".into(), language: "es".into(), ..Default::default() };

        // Static core prefix is strictly byte-identical across different learner states.
        let prompt_a = build_system_prompt_with_profile(&outline, None, Some(&profile_a));
        let prompt_b = build_system_prompt_with_profile(&outline, None, Some(&profile_b));
        assert_eq!(
            &prompt_a[..DIDACTUM_STATIC_SYSTEM_PROMPT.len()],
            &prompt_b[..DIDACTUM_STATIC_SYSTEM_PROMPT.len()],
            "static core prefix must be strictly byte-identical across learner states"
        );

        // Across turns and hot overlays, the full system prompt never mutates with auto-attached
        // [ACTIVE SKILL: ...] blocks (playbooks arrive on demand via load_skill tool results).
        let turn_quiet = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            Some(&profile_a),
            "What is 7 times 8?",
            &registry,
        );
        let turn_slideshow = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            Some(&profile_a),
            "Build a slideshow on Hohmann transfers",
            &registry,
        );
        let turn_hot = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            Some(&profile_a),
            "Help me with my oscilloscope lab",
            &registry,
        );

        assert_eq!(turn_quiet, DIDACTUM_STATIC_SYSTEM_PROMPT);
        assert_eq!(
            turn_slideshow, DIDACTUM_STATIC_SYSTEM_PROMPT,
            "slideshow turn must not invalidate Tier-0 KV prefix cache"
        );
        assert_eq!(
            turn_hot, DIDACTUM_STATIC_SYSTEM_PROMPT,
            "hot-skill turn must not invalidate Tier-0 KV prefix cache"
        );
        assert!(!turn_quiet.contains("\n[LEARNER PROFILE]\n"), "mutable profile block belongs in Tier 2, not Tier 0 system");
        assert!(!turn_quiet.contains("## Current Library Context"), "mutable library outline belongs in Tier 2, not Tier 0 system");
        assert!(!turn_slideshow.contains("[ACTIVE SKILL:"));
        assert!(!turn_hot.contains("[ACTIVE SKILL:"));

        // Tier-2 ephemeral tail carries mutable profile, library, misconceptions, bridges, and recent forms.
        let tail = build_tier2_context_tail(
            &outline,
            None,
            Some(&profile_b),
            &["shader.wave".to_string(), "audio.strudel".to_string()],
            None,
            &[],
            None,
        );
        assert!(tail.contains("[LEARNER PROFILE]"));
        assert!(tail.contains("nurse"));
        assert!(tail.contains("[RECENT FORMS]\nrecent: shader.wave, audio.strudel"));
        assert!(!tail.contains("[THIS CONVERSATION]"), "empty trail must emit no section");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_formats_ride_in_the_tail_and_leave_the_cached_system_alone() {
        let read = crate::capabilities::RecentFormat::read;
        let outline = LibraryOutline {
            recent_formats: vec![
                read("Waves", protocol::ExplainerKind::Lesson, "<didactum-plot></didactum-plot><didactum-quiz></didactum-quiz>"),
                read("Orbits", protocol::ExplainerKind::Notebook, "<didactum-stepper></didactum-stepper><didactum-solve></didactum-solve>"),
            ],
            ..Default::default()
        };
        let plain = build_tier2_context_tail(&LibraryOutline::default(), None, None, &[], None, &[], None);
        let tail = build_tier2_context_tail(&outline, None, None, &[], None, &[], None);
        let block = &tail[tail.find("\n[RECENT FORMATS]\n").expect("block")..];
        assert!(block.contains("lesson simulation: plot+quiz; notebook guided-proof: stepper+solve"), "{block}");
        assert!(tail.len() - plain.len() <= 220, "{} bytes", tail.len() - plain.len());
        assert!(!plain.contains("[RECENT FORMATS]"));
        assert_eq!(build_system_prompt_for_turn(&outline, None, None, "hi"), DIDACTUM_STATIC_SYSTEM_PROMPT);
    }

    #[test]
    fn conversation_trail_renders_last_six_live_artifacts_oldest_first_when_non_empty() {
        let entry = |seq: i64, id: &str, title: &str, origin: TrailOrigin, deleted: bool| TrailEntry {
            id: format!("t-{seq}"),
            conversation_id: "c1".into(),
            seq,
            explainer_id: id.into(),
            slug: id.into(),
            title: title.into(),
            kind: protocol::ExplainerKind::Lesson,
            version: 1,
            current_version: 1,
            origin,
            message_id: None,
            deleted,
            created_at: seq,
        };
        let long_title = "A very long lesson title that exceeds sixty characters by quite a lot to verify clipping";
        let trail = vec![
            entry(1, "e1", "Oldest Dropped", TrailOrigin::Opened, false),
            entry(2, "e2", "Second Opened", TrailOrigin::Opened, false),
            entry(3, "e2", "Second Updated", TrailOrigin::Made, false),
            entry(4, "e-del", "Deleted Lesson", TrailOrigin::Made, true),
            entry(5, "e3", "Third", TrailOrigin::Made, false),
            entry(6, "e4", "Fourth", TrailOrigin::Opened, false),
            entry(7, "e5", "Fifth", TrailOrigin::Made, false),
            entry(8, "e6", "Sixth", TrailOrigin::Made, false),
            entry(9, "e7", long_title, TrailOrigin::Made, false),
        ];
        let tail = build_tier2_context_tail(
            &LibraryOutline::default(), None, None, &[], None, &trail, None,
        );
        assert!(tail.contains("[THIS CONVERSATION]"));
        assert!(!tail.contains("explainer_id=e1"), "must keep only the last 6 live artifacts");
        assert!(!tail.contains("explainer_id=e-del"), "deleted artifacts must be omitted");
        let pos_e2 = tail.find("- explainer_id=e2 kind=lesson title=\"Second Updated\" (made here)").expect("e2");
        let pos_e4 = tail.find("- explainer_id=e4 kind=lesson title=\"Fourth\" (opened)").expect("e4");
        let clipped = clip(long_title, 60);
        let pos_e7 = tail.find(&format!("- explainer_id=e7 kind=lesson title=\"{clipped}\" (made here)")).expect("e7");
        assert!(pos_e2 < pos_e4 && pos_e4 < pos_e7, "trail must remain oldest first");
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn every_prompt_stage_example_verb_and_form_compiles_cleanly() {
        use std::collections::BTreeSet;

        // 1. Registered forms and named forms in THE STAGE must match bidirectionally:
        //    registered ⊆ named AND named ⊆ registered (kills unregistered form mutations like `math.graph`).
        let registered: BTreeSet<&str> =
            stage::registry().entries().iter().map(|(id, _)| *id).collect();
        let stage_form_line = DIDACTUM_STATIC_SYSTEM_PROMPT
            .lines()
            .find(|l| l.contains("Switch forms with @<form-id>"))
            .expect("THE STAGE form list line");
        let list_start = stage_form_line.find('(').expect("open paren for form list") + 1;
        let list_end = stage_form_line[list_start..]
            .find(';')
            .map(|i| list_start + i)
            .expect("semicolon ending form list");
        let named_forms: BTreeSet<&str> = stage_form_line[list_start..list_end]
            .split(',')
            .map(|tok| tok.trim().trim_matches('`'))
            .filter(|tok| !tok.is_empty())
            .collect();
        assert_eq!(
            named_forms, registered,
            "THE STAGE form list must equal registered forms exactly (no missing or unregistered forms)"
        );

        // Also scan every `@<family>.<name>` token across the entire static prompt.
        let extract_at_forms = |text: &str| -> BTreeSet<String> {
            let mut found = BTreeSet::new();
            let bytes = text.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'@' {
                    let start = i + 1;
                    let mut end = start;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || bytes[end] == b'.'
                            || bytes[end] == b'_')
                    {
                        end += 1;
                    }
                    let token = &text[start..end];
                    if token.contains('.') && token != "example" && !token.starts_with('.') && !token.ends_with('.') {
                        found.insert(token.to_string());
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
            found
        };

        for form_ref in extract_at_forms(DIDACTUM_STATIC_SYSTEM_PROMPT) {
            assert!(
                registered.contains(form_ref.as_str()),
                "static prompt references unregistered form `@{form_ref}`"
            );
        }

        for id in &registered {
            let form = stage::registry().get(id).expect("registered form");
            let mut s = stage::Session::new(format!("form-{id}"));
            let script = if *id == "board" {
                format!("{}\n", form.card().example)
            } else {
                format!("@{id}\n{}\n@end\n", form.card().example)
            };
            s.feed(&script);
            s.finish();
            assert!(!s.log().is_empty(), "form `{id}` example produced zero ops");
            assert!(
                !s.findings().iter().any(|f| f.severity == stage::Severity::Error
                    || f.message.starts_with("Skipped ")),
                "form `{id}` example produced findings: {:?}",
                s.findings()
            );
        }

        // 2. Every `<stage>...</stage>` example block in the prompt must compile cleanly with zero
        //    errors, zero `Skipped` warnings, and real semantic IR objects (no silently dropped options).
        let mut cursor = DIDACTUM_STATIC_SYSTEM_PROMPT;
        let mut compiled_examples = Vec::new();
        while let Some(open) = cursor.find("<stage>\n") {
            let after_open = &cursor[open + "<stage>\n".len()..];
            let close = after_open.find("</stage>").expect("closing </stage>");
            let body = &after_open[..close];
            let block_idx = compiled_examples.len() + 1;
            let mut s = stage::Session::new(format!("prompt-ex-{block_idx}"));
            s.feed(body);
            s.finish();
            assert!(!s.log().is_empty(), "prompt example #{block_idx} produced zero ops");
            let bad: Vec<_> = s
                .findings()
                .into_iter()
                .filter(|f| {
                    f.severity == stage::Severity::Error || f.message.starts_with("Skipped ")
                })
                .collect();
            assert!(
                bad.is_empty(),
                "prompt example #{block_idx} has unimplemented syntax: {bad:?}"
            );
            compiled_examples.push(s);
            cursor = &after_open[close + "</stage>".len()..];
        }
        assert_eq!(compiled_examples.len(), 3, "expected 3 <stage> examples in prompt");

        // Three different crafts: a rig to run, a thing opened up, a wrong belief to catch.
        let holds = |at: usize, want: fn(&stage::Op) -> bool| {
            compiled_examples[at].scene().iter().any(|(_, op)| want(op))
        };
        assert!(holds(0, |op| matches!(op, stage::Op::Embed { tag: stage::ir::KitTag::DidactumKinetic, .. })));
        assert!(holds(1, |op| matches!(op, stage::Op::Say { .. })));
        assert!(holds(2, |op| matches!(op, stage::Op::Mark { mark, hidden: true, .. } if mark == "lie")));
        assert!(holds(2, |op| matches!(op, stage::Op::Mark { mark, .. } if mark == "reveal")));

        // 3. Every verb taught in THE STAGE compiles cleanly through stage::Session.
        let mut verbs = stage::Session::new("prompt-verbs");
        verbs.feed(concat!(
            "scene \"Verbs\"\n",
            "put a \"Alpha\"\n",
            "put b \"Beta\" right-of a\n",
            "put bob \"bob\" as:handle feel:heavy\n",
            "link a -> b \"causes\"\n",
            "write note \"$x^2$\" below a\n",
            "mark a circle\n",
            "mark b lie why:\"wrong\"\n",
            "mark b reveal\n",
            "set bob feel:detent x:0.5\n",
            "sound rise\n",
            "sound fall\n",
            "say \"Watch [this]{t}.\"\n",
            "mark a spotlight @t\n",
            "beat\n",
            "beat wait:bob\n",
            "drop note\n",
        ));
        verbs.finish();
        assert!(!verbs.log().is_empty());
        let bad_verbs: Vec<_> = verbs
            .findings()
            .into_iter()
            .filter(|f| f.severity == stage::Severity::Error || f.message.starts_with("Skipped "))
            .collect();
        assert!(bad_verbs.is_empty(), "taught verbs produced errors/skips: {bad_verbs:?}");

        // 4. ALL built-in skills (especially `sound` and `packs`): every referenced `@form` must be
        //    registered, every `<stage>...</stage>` block must compile with zero Error/Skipped and
        //    real ops, and every `sound ...` verb taught in `sound.md` must compile cleanly.
        let registry = SkillRegistry::builtin();
        let mut skill_stage_blocks = 0usize;
        for skill in registry.all() {
            for form_ref in extract_at_forms(&skill.instructions) {
                assert!(
                    registered.contains(form_ref.as_str()),
                    "built-in skill `{}` references unregistered form `@{form_ref}`",
                    skill.id
                );
            }
            let mut sc = skill.instructions.as_str();
            while let Some(open) = sc.find("<stage>\n") {
                let after_open = &sc[open + "<stage>\n".len()..];
                let close = after_open.find("</stage>").expect("closing </stage> in skill");
                let body = &after_open[..close];
                skill_stage_blocks += 1;
                let mut s = stage::Session::new(format!("skill-{}-{skill_stage_blocks}", skill.id));
                s.feed(body);
                s.finish();
                assert!(
                    !s.log().is_empty(),
                    "skill `{}` stage block #{skill_stage_blocks} produced zero ops",
                    skill.id
                );
                let bad: Vec<_> = s
                    .findings()
                    .into_iter()
                    .filter(|f| {
                        f.severity == stage::Severity::Error || f.message.starts_with("Skipped ")
                    })
                    .collect();
                assert!(
                    bad.is_empty(),
                    "skill `{}` stage block #{skill_stage_blocks} has unimplemented syntax: {bad:?}",
                    skill.id
                );
                sc = &after_open[close + "</stage>".len()..];
            }
            if skill.id == "sound" {
                for line in skill.instructions.lines() {
                    for seg in line.split('`').skip(1).step_by(2) {
                        if seg.starts_with("sound ") {
                            let mut s = stage::Session::new("skill-sound-verb");
                            s.feed(seg);
                            s.finish();
                            assert!(
                                !s.log().is_empty(),
                                "sound.md verb `{seg}` produced zero ops"
                            );
                            let bad: Vec<_> = s
                                .findings()
                                .into_iter()
                                .filter(|f| {
                                    f.severity == stage::Severity::Error
                                        || f.message.starts_with("Skipped ")
                                })
                                .collect();
                            assert!(
                                bad.is_empty(),
                                "sound.md verb `{seg}` failed to compile: {bad:?}"
                            );
                        }
                    }
                }
            }
            if skill.id == "packs" {
                for id in &registered {
                    assert!(
                        skill.instructions.contains(id),
                        "packs.md should document registered form `{id}`"
                    );
                }
            }
        }
        assert!(skill_stage_blocks >= 4, "expected compiled <stage> blocks in sound.md and packs.md");
    }
}
