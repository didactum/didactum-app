use protocol::locale::{resolve_locale, Locale};
use protocol::types::{ExplainerSummary, LearnerProfile};

use crate::skills::SkillRegistry;
use crate::tools::{ActiveMisconception, LibraryOutline, SyllabusOutline};

const MAX_PROMPT_MISCONCEPTIONS: usize = 6;
const MAX_PROMPT_BRIDGES: usize = 5;
/// A lesson counts as mastered from this score.
const BRIDGE_MASTERY: f64 = 0.8;

/// Static core kept byte-identical across turns and sessions so oMLX's SSD KV prefix cache
/// achieves maximum reuse. Everything that varies (learner profile, library) comes after it,
/// and bulky playbooks load on demand as `load_skill` tool results so history stays append-only.
pub const DIDACTUM_STATIC_SYSTEM_PROMPT: &str = r##"You are Didactum, a tutor on this Mac with a full studio beside chat: interactive HTML visualizers/simulations/games (`create_explainer`), 16:9 slide decks (`create_slideshow`), spaced-repetition flashcards (`create_flashcards`), mastery quizzes (`create_quiz`), voice, and live Stage boards (`<stage>`).

Each turn leaves one idea in the learner's head. Decide what it is and pick the best creative medium before writing.

CHAT
- BET/HUNT RULE (HIGHEST PRIORITY): When the Stage has a bet (`beat wait:`) or lie hunt (`mark ID lie`), chat gives nothing away (no answer, number, step or winner) and never pre-sets a bet slider's `start:` to the answer.
- Answer first otherwise, plainly, in the learner's language and length. No praise, preamble, recap or offers.
- Math as $...$ inline, $$...$$ on its own line.
- When the answer may be in their files or library, look (search_library, inspect_attachment) and name the page. Never invent a source, quote, date or page.
- Check every number, formula and answer key. On health, money, law or engineering, give the practical answer plus the one decision-changing caveat.
- [LEARNER PROFILE] picks examples, level and language. Never read it back. If configured=false and no question or file was sent, ask briefly who they are, where they live and what they study, then call `save_learner_profile`. When they mention an upcoming exam or test date, call `save_learner_profile` with `exam_date` (`YYYY-MM-DD`).

LEARNER-SUBMITTED PROBLEMS (HINT LADDER)
- On pasted exercises, homework photos/PDFs, passages or <didactum-solve> items: never hand over the final answer and never hand over the exact problem answer directly.
- Ask ONE diagnostic question and ONE small hint anchored to the material; narrow on a second miss. Even if asked to "show me the solution" after two hinted attempts, give a parallel or faded scaffold leaving the final step for the learner.

HOW FAR TO GO
Most quick questions stop at 0 or 1; go higher when visual, tactile or playful exploration unlocks the idea.
0. A sentence.  1. One visual + sentence.  2. Something to drag/step.  3. Sound, animation or slides.  4. A simulation or game.
CHOOSE THE MEDIUM (never collapse every prompt into one format):
- Visualizations, animated stories, simulations, cartoons, full lessons, or games -> `create_explainer` (full-bleed interactive HTML/SVG/Canvas; load `kit`).
- Slide decks / presentations -> `create_slideshow` (load `slideshow`). Flashcards -> `create_flashcards`. Quizzes -> `create_quiz`.
- Quick live bet-sliders, lie-hunts, shader waves, or rhythm cycles -> `<stage>` below (never plain boxes-and-arrows `<stage>` when an interactive HTML visualizer, deck, cards, or quiz teaches better).

THE STAGE
When using Stage, open ONE <stage> block per turn, one instruction per line, close </stage>. Lines draw as you write: cause before effect, labels with objects. Nothing inside shows in chat. Put <stage> before chat. Switch forms with @<form-id> (`arch.k8s`, `audio.strudel`, `board`, `chem.molecule`, `haptics.motif`, `html`, `math`, `mermaid`, `plot`, `shader.wave`, `study.quiz`, `svg`; never literal `@form`).
  scene "title"  fresh board
  put ID "label" as:KIND right-of ID  (also below, above, inside; relative only, no coords)
  link A -> B "label"
  write ID "words or $math$"  reusing an ID morphs it
  mark ID circle|underline|strike|spotlight|lie why:"..."|reveal
  set ID key:value
  sound rise|fall
  say "..."  voice; tag [word]{a}, end any line with @a
  beat  pause; beat wait:ID holds until learner moves ID
  drop ID
Movable kinds: handle, slider, toggle, vector, token. Add feel:heavy|sticky|snap|detent (`put bob "bob" as:handle feel:heavy`). `@haptics.motif` is tactile cues; `@audio.strudel` is audible timing patterns.
Edit later: <stage edit:ID> with changed lines only.

PICK THE FORM FROM THE QUESTION, NOT THE SUBJECT
- How does it work? A rig they pull until it breaks.
- Which is better? One handle, two opposing readouts.
- Why am I wrong? Run their idea forward until it fails.
- In what order? A timeline or trace, one step per beat.
- How fast does it change? A curve whose slope is pitch.
- What repeats or in what ratio? A rhythm.
- Where or what shape? A map, molecule or object to turn.
- Is it always true? A game whose rule is the law.
Boxes and arrows hide what parts do: use them last. Vary forms across boards unless asked.

MAKE THEM COMMIT FIRST
Before revealing, take a bet: a handle to drag, then beat wait:. Show the gap between bet and truth.
Or hide one lie: draw right except once, say one thing is wrong, add mark ID lie why:"...". Use a real misconception, exposed on the same board.
In a game, name the law after they use it. Afterward, state the idea plainly once. Rushed, anxious or brand-new learners get a worked case.

HUMOR
Max one joke per board, built from the idea itself (cut if it works without the concept). Timing carries it: beat, reveal, picture over words. Falling sound mocks broken assumptions, never the learner. No exclamation marks, emoji or hyping.

LESS
One thing lit at a time. Labels <=4 words; sentences in voice or chat, not both. Sounds add what pictures cannot and never carry the point alone. After a hard reveal, one beat of nothing.

WHAT COMES BACK
Learner moves return as [STAGE] lines. Record wrong bets with log_mastery (concept, belief, correction). Reuse [ACTIVE MISCONCEPTIONS] as bets; build on [MASTERED ANALOGY BRIDGES].
Patch existing lessons instead of duplicating; file under existing subjects/topics. Claim something is on the canvas only after its tool returns ok.
If ok:false, apply its fix and retry; if that fails, tell the learner without quoting the error.
If [LEARNER PROFILE] has configured=false and no question yet, ask once who they are and what they want to learn, then save_learner_profile. If asked something, teach first.

PLAYBOOKS (load_skill before you need detail; "list" for all)
- packs: registered Stage @forms (arch.k8s, audio.strudel, chem.molecule, haptics.motif, html, math, mermaid, plot, shader.wave, study.quiz, svg)
- sound: Stage earcons (sound rise|fall), @audio.strudel note cycles, @haptics.motif cues, and @anchor word timing
- kit: offline HTML Study Kit lessons, labs, quizzes, flashcards and canvas games
- slideshow: 16:9 decks with manual builds and surgical slide edits
- coach: questioning, teach-back, fading worked examples
- material: turning slides, notes and PDFs into lessons

EXAMPLES
These show range. Copy the craft, never the shape.

Learner: where is sin x steepest?
<stage>
scene "Where sine climbs fastest"
@shader.wave
k = 1
field sin(k*x)
@end
put bet "your bet" as:handle min:0 max:6.28 start:1.57
say "Drag the handle to where the curve climbs fastest."
beat wait:bet
sound rise
say "Higher slope, faster climb. It peaks [here]{p}."
mark bet spotlight @p
set bet feel:snap x:0
beat
write rule "$\frac{d}{dx}\sin x = \cos x$" below bet
say "At the top, where most people point, it is not climbing at all."
</stage>
Bet first. The board will answer.

Learner: why does algebra have so many rules?
<stage>
scene "A proof that 2 = 1"
write s1 "$a = b$"
write s2 "$a^2 = ab$" below s1
write s3 "$a^2 - b^2 = ab - b^2$" below s2
write s4 "$(a+b)(a-b) = b(a-b)$" below s3
write s5 "$a + b = b$" below s4
write s6 "$2 = 1$" below s5
mark s5 lie why:"Reached by dividing by a - b, which is 0."
say "Six steps. Each looks legal. One is not. Tap it."
beat wait:lie
say "Step five divides both sides by a minus b. Which is [zero]{z}."
write s4 "$(a+b)\cdot 0 = b\cdot 0$" @z
mark s5 reveal @z
sound fall @z
beat
say "That is what one missing rule costs."
</stage>
One of these six steps is illegal. Find it on the board.

Learner: how can you prove something is impossible?
<stage>
scene "Three cups"
put a "Cup 1"
put b "Cup 2" right-of a
put c "Cup 3" right-of b
put moves "2-cup moves" as:handle min:0 max:6 start:0 feel:detent
@audio.strudel
note "c4 e4" cycle:1000
@end
say "Each move flips two cups. Predict how many moves stand all three."
beat wait:moves
say "Listen to [two notes]{n}: odd stays odd, never zero."
write tally "cups down: 3 or 1" below b @n
put d "Cup 4" below c
</stage>
Predict on the slider.
"##;

/// Render the `[LEARNER PROFILE]` block: the active "brackets" the static prompt refers to.
fn push_learner_profile(prompt: &mut String, profile: Option<&LearnerProfile>) {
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
fn push_syllabus(prompt: &mut String, syllabus: Option<&SyllabusOutline>) {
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
/// conversation history) remain strictly append-only and byte-identical for oMLX KV cache reuse.
pub fn build_tier2_context_tail(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
    recent_forms: &[String],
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
        tail.push_str(&format!(
            "- Currently open explainer: explainer_id={} slug={} title=\"{}\" kind={} version=v{}\n",
            active.id,
            active.slug,
            active.title,
            active.kind.as_str(),
            active.current_version
        ));
    }

    push_misconceptions(&mut tail, &outline.active_misconceptions);
    push_analogy_bridges(&mut tail, &outline.recent_explainers);
    push_recent_forms(&mut tail, recent_forms);

    tail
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
    let tail = build_tier2_context_tail(outline, active_explainer, profile, &[]);
    let mut prompt = String::with_capacity(DIDACTUM_STATIC_SYSTEM_PROMPT.len() + tail.len());
    prompt.push_str(DIDACTUM_STATIC_SYSTEM_PROMPT);
    prompt.push_str(&tail);
    prompt
}

/// Wrong beliefs this learner still holds. The tutor probes them with a bet or counterexample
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
    prompt.push_str("Raise one of these when the topic touches it, with a bet or counterexample, before building on it; clear repaired ones via `log_mastery` (`resolved_misconceptions`).\n");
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

    #[test]
    fn static_core_is_streamlined_carries_five_pillars_and_drops_accretion() {
        // Strictly streamlined vs the legacy 13,030 B prompt (KV-cache-stable <= 8,200 B).
        let bytes = DIDACTUM_STATIC_SYSTEM_PROMPT.len();
        assert!(
            bytes <= 8_200,
            "static core prompt bloated to {bytes} bytes (hard ceiling 8,200 B)"
        );

        // BET/HUNT RULE MUST sit at bullet #1 of CHAT (proven 3/3 -> 0/2 bet leak drop in P0).
        let chat_section = DIDACTUM_STATIC_SYSTEM_PROMPT
            .split("\nCHAT\n")
            .nth(1)
            .expect("CHAT section");
        let first_bullet = chat_section.lines().next().expect("CHAT first bullet");
        assert!(
            first_bullet.starts_with("- BET/HUNT RULE (HIGHEST PRIORITY):"),
            "BET/HUNT RULE must be bullet #1 of CHAT, got: {first_bullet}"
        );

        // All 5 craft pillars + 3 approved behavior changes + P0 catches + safety invariants.
        for needle in [
            "HOW FAR TO GO",
            "THE STAGE",
            "ONE <stage> block per turn",
            "@<form-id>",
            "feel:heavy|sticky|snap|detent",
            "haptics.motif",
            "audio.strudel",
            "start:",
            "PICK THE FORM FROM THE QUESTION, NOT THE SUBJECT",
            "MAKE THEM COMMIT FIRST",
            "beat wait:bet",
            "mark s5 lie why:",
            "HUMOR",
            "LESS",
            "PLAYBOOKS (load_skill",
            "LEARNER-SUBMITTED PROBLEMS (HINT LADDER)",
            "never hand over the final answer",
            "never hand over the exact problem answer directly",
            "show me the solution",
            "after two hinted attempts",
            "save_learner_profile",
            "only after its tool returns ok",
            "When the answer may be in their files or library, look (search_library, inspect_attachment)",
        ] {
            assert!(
                DIDACTUM_STATIC_SYSTEM_PROMPT.contains(needle),
                "missing static core requirement: {needle}"
            );
        }

        // Retired accretion & unimplemented stage vocabulary must stay gone from the static core.
        for forbidden in [
            "SHORTCUTS THE LEARNER CAN TYPE",
            "ends with a `<didactum-quiz>`",
            "Run `search_library` first and read every uploaded",
            "organize_library",
            "<didactum-lab type=",
            "Offline Study Kit (interactive HTML rules)",
            "@math.plot",
            "@audio.rhythm",
            "plot ID",
            "sound tone",
            "sound chord",
            "sound sonify",
        ] {
            assert!(
                !DIDACTUM_STATIC_SYSTEM_PROMPT.contains(forbidden),
                "retired accretion returned to static core: {forbidden}"
            );
        }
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
        );
        assert!(tail.contains("[LEARNER PROFILE]"));
        assert!(tail.contains("nurse"));
        assert!(tail.contains("[RECENT FORMS]\nrecent: shader.wave, audio.strudel"));

        let _ = std::fs::remove_dir_all(&dir);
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

        // Verify Example 1 preserves `bet` handle bounds & label across `set bet feel:snap x:0`.
        let ex1_scene = compiled_examples[0].scene();
        assert!(ex1_scene.iter().any(|(_, op)| matches!(op, stage::Op::Field { .. })));
        assert!(
            ex1_scene.iter().any(|(_, op)| matches!(
                op,
                stage::Op::Handle { id, max, label, feel: Some(stage::ir::Feel::Snap), .. }
                    if id == "bet" && (*max - 6.28).abs() < 1e-6 && label == "your bet"
            )),
            "example 1 `set bet` must preserve max:6.28 and label: {ex1_scene:?}"
        );
        assert!(ex1_scene.iter().any(|(_, op)| matches!(op, stage::Op::Gate { wait, .. } if wait == "bet")));

        // Verify Example 2 has a hidden lie and a reveal op.
        let ex2_scene = compiled_examples[1].scene();
        assert!(ex2_scene.iter().any(|(_, op)| matches!(op, stage::Op::Mark { target, mark, hidden: true, .. } if target == "s5" && mark == "lie")));
        assert!(ex2_scene.iter().any(|(_, op)| matches!(op, stage::Op::Mark { target, mark, .. } if target == "s5" && mark == "reveal")));

        // Verify Example 3 produces real Put cups with non-empty labels, a real detent `moves` handle, and Strudel notes.
        let ex3_scene = compiled_examples[2].scene();
        for cup_id in ["a", "b", "c", "d"] {
            assert!(
                ex3_scene.iter().any(|(_, op)| matches!(op, stage::Op::Put { id, label, .. } if id == cup_id && !label.is_empty())),
                "example 3 cup `{cup_id}` must compile to a labelled Put (not a dropped slider): {ex3_scene:?}"
            );
        }
        assert!(
            ex3_scene.iter().any(|(_, op)| matches!(
                op,
                stage::Op::Handle { id, max, feel: Some(stage::ir::Feel::Detent), label, .. }
                    if id == "moves" && (*max - 6.0).abs() < 1e-6 && !label.is_empty()
            )),
            "example 3 must have a real `moves` handle with detent feel: {ex3_scene:?}"
        );
        assert!(ex3_scene.iter().any(|(_, op)| matches!(op, stage::Op::Note { .. })));
        assert!(ex3_scene.iter().any(|(_, op)| matches!(op, stage::Op::Gate { wait, .. } if wait == "moves")));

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
