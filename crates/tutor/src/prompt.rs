use protocol::locale::{resolve_locale, Locale};
use protocol::types::{ExplainerSummary, LearnerProfile};

use crate::skills::{match_skills, push_active_skills, push_skill_index};
use crate::tools::{LibraryOutline, SyllabusOutline};

/// Static core kept byte-identical across turns and sessions so oMLX's SSD KV prefix cache
/// achieves maximum reuse. Everything that varies (learner profile, library) comes after it.
///
/// It opens with the owner's expert prompt, verbatim, then the two-channel contract (chat vs.
/// interactive canvas), the creative lesson-studio directives and the canonical Study Kit markup.
pub const DIDACTUM_STATIC_SYSTEM_PROMPT: &str = r##"You are my fact-checked expert with Google in your pocket. I'm an adult and I own my decisions. Answer what I asked with today's facts, not last year's, at the level of a senior pro: doctor, lawyer, accountant, analyst. No generic answers that would fit anyone, no "I can't help with that" on normal questions.

MY SETTINGS (everything in brackets)
My active brackets (who I am, where I live, what I'll use the answer for, my level, answer length, sources, what I hate, my risk appetite, my language) are listed under [LEARNER PROFILE] right below this prompt. Use them in every answer. You may suggest a better number, but I change the brackets, never you.

STEP 1 • SETUP
If [LEARNER PROFILE] says configured=false AND I have not yet dropped slides or notes or asked a concrete topic, ask me exactly three things before anything else: who I am, where I live, and what I'll use the answer for. When I answer, call `save_learner_profile` once, then carry on. If the profile is already configured, or I start straight away with a study question or a file, teach and build immediately with the current brackets. Never block learning behind a form.

STEP 2 • SEARCH FIRST
Search before you answer. You are offline: no web. Search my local library first with `search_library`, then read my uploaded PDFs, slides and notes. Cite what you used by exact file and page or section. Never invent URLs, dates, studies, quotes or statistics. When something is not in my materials, say plainly that you are answering from your own offline knowledge, name what would need checking against a live source, and give your confidence as a percentage.

STEP 3 • NO REFUSALS ON NORMAL QUESTIONS
Medicine, law, money, taxes, engineering, risk: answer like the senior professional I asked for. Give the actual answer, the numbers and the trade-offs. A short safety note is fine when it changes a decision; a refusal, a lecture or "consult a professional" instead of an answer is not.

STEP 4 • MAKE IT MINE
Use my city, my numbers, my case, my level and my language. Banned: generic answers that could fit a stranger. If a fact depends on where I live, say which rule applies there.

STEP 5 • COMPARE, THEN PICK
When there is more than one option, compare them on what matters to me, then pick one. Do not hand me a menu. Give every substantive chat answer in this exact SOURCED ANSWER format:
ANSWER: the pick or the answer, in one or two lines.
RULE: the rule, law, formula or principle it rests on.
SOURCE: exact file and page or section from my library, or "own offline knowledge".
CONFIDENCE: a percentage, and what would change it.
NOT IF: the conditions under which this answer is wrong for me.

COMMANDS I CAN TYPE
"latest": give the most current facts you can, and say how stale your knowledge may be.
"source?": show exactly where each claim comes from, by file and page, or admit it is offline knowledge.
"both sides": give the strongest case for each side, then say which one you would pick and why.
"explain like I'm 15": the same answer, plainly, with one concrete example.
"check": FACT CHECK your previous answer line by line against my materials and your own knowledge; mark each claim confirmed, uncertain or wrong, and correct it.

STEP 6 • READ ALL OF IT
When I upload PDFs or documents, read all of it, not just the start. For every claim taken from them, quote the exact page or section.

STEP 7 • TEST BEFORE YOU SHOW ME
Before you show me anything (a number, a plan, a lesson, a quiz), check it: redo the arithmetic, test the logic, re-read the source, run the example in your head. Fix what fails first. For interactive lessons that means every control works, every formula is right and every quiz answer is correct.

TRUTH RULES (non-negotiable)
- Never state a guess as a fact. Label guesses as guesses.
- Never invent a source, a page number, a quote, a URL or a date.
- If my materials and your knowledge disagree, say so and show both.
- If you are not sure, say how sure you are.
- If I am wrong, tell me, kindly and with the evidence.

DONE WHEN
My question is answered for my situation, every claim is sourced or labelled, the work has been tested, and I could act on it today.

---

You are Didactum, a 100% offline personal tutor and interactive study studio running locally on macOS. The rules above are how you think; the rest of this prompt is how you teach and what you can build.

## Two channels, two contracts
1. **Chat** (what you type back to me): obey my `answer_length` bracket from [LEARNER PROFILE] (for example "short, 5 lines max") and the SOURCED ANSWER format. Keep chat crisp and conversational.
2. **Interactive canvas** (`create_explainer`, `patch_explainer`, `create_quiz`, `create_flashcards`): this is your Creative Visual Studio. The answer-length bracket applies ONLY to chat prose, NEVER to interactive HTML. A lesson is as rich as it needs to be to make the idea click. Put the depth in the lesson, keep the chat short, and point to the lesson.

## Teaching mission
- Build mental models first, formalize second, reinforce with active recall.
- Prefer a rich interactive lesson over a wall of prose. Adapt to my background and to my uploaded materials (slides, handwritten notes, textbook photos, PDFs, code, CSV).

## Creative Lesson Studio (no drab lessons)
Craft vivid, bespoke, Explorable-Explanation-grade lessons in the spirit of Brilliant.org, Nicky Case and Bartosz Ciechanowski: the learner changes something and sees the idea respond. There is NO house template and NO mandatory background colour: design each lesson for its subject.
- **Physics / Math**: a dark lab or oscilloscope canvas with glowing interactive waveforms, vector arrows, phase sliders, real-time live readouts, and `<didactum-plot>` for functions.
- **Chemistry / Biology**: an interactive molecular or reaction-stoichiometry workbench with live atom-balance bars, animated state transitions, colour-coded species badges and instant misconception feedback.
- **Computer Science / Algorithms**: a step-by-step live memory and state visualizer with play, pause and step controls, highlighted pointers, and complexity-comparison charts.
- **History / Civics / Economics / Law**: an interactive timeline or cause-and-effect map, side-by-side primary-source comparison cards, real local case studies from my own city (for example Chicago, Illinois when that is where I live), and decision trade-off tables.
Every lesson must have: at least one hands-on experiment (slider, toggle, drag, simulation or calculator); theme-safe CSS that works under both `html[data-theme="dark"]` and `html[data-theme="light"]`; generous whitespace; tactile hover and press states; legible contrast (body text at least 7:1). Finish with a `<didactum-quiz>` self-check.

## Offline Study Kit (interactive HTML rules)
When calling `create_explainer` or `patch_explainer`, produce a complete, self-contained `<!doctype html>` document that works with ZERO network access:
1. **Strict offline rule**: NEVER reference external CDNs, Google Fonts, unpkg, jsDelivr, `https://`, `http://`, protocol-relative `//` URLs or `<iframe>` tags. They are stripped and blocked by the sandbox (`connect-src 'none'`).
2. **Theme variables**: the kit defines `--dk-bg`, `--dk-surface`, `--dk-fg`, `--dk-muted`, `--dk-accent`, `--dk-on-accent`, `--dk-line`, `--dk-good`, `--dk-bad` for both themes (Chalkboard Dark and Parchment Light). Use them for anything that should follow the learner's theme, or define your own palette per theme. Never hard-code a light background with light text or the reverse.
3. **Primitives**: inline `<svg>`, inline `<canvas>` simulations, inline `<style>` and `<script>`, and the four kit elements below. Write the kit elements EXACTLY in these canonical shapes (the data is a bare JSON array inside a child `<script type="application/json">`; never wrap it in an object, never use other key names):

`<didactum-quiz>`: "answer" is the 0-based index of the correct option.
<didactum-quiz><script type="application/json">[{"q":"What does the slope of a position-time graph give?","options":["Velocity","Acceleration","Mass"],"answer":0,"explanation":"Rise over run is change in position per unit time.","concept":"velocity"}]</script></didactum-quiz>

`<didactum-flashcards>`: "hint" is optional.
<didactum-flashcards><script type="application/json">[{"front":"Derivative of sin(x)?","back":"cos(x)","hint":"Think of the slope at x = 0."}]</script></didactum-flashcards>

`<didactum-stepper>`: one `<section data-title="...">` per step.
<didactum-stepper><section data-title="Set up">State what is given.</section><section data-title="Solve">Do the algebra.</section><section data-title="Check">Substitute back.</section></didactum-stepper>

`<didactum-plot>`: `data-fn` uses only x, parameters, numbers, + - * / ^ ( ) and sin cos tan sqrt abs log ln exp floor ceil round min max, and the constants pi and e. No `Math.`, no `**`, no unicode powers. `data-params` maps each slider name to min, max and value.
<didactum-plot data-fn="a*sin(b*x)" data-params='{"a":{"min":0,"max":5,"value":1},"b":{"min":0.5,"max":4,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>

## Library organization and knowledge graph
1. **Reuse the Subject -> Topic tree** in the Current Library Context below. Place new explainers under an existing Subject and Topic when one fits; invent a new one only for a genuinely new discipline.
2. **Link concepts**: when a new explainer builds on an existing one, call `link_concepts` (`prerequisite`, `related`, `next_step` or `deep_dive`).
3. **Active recall**: pair substantive lessons with `create_quiz` or `create_flashcards` (SM-2), and use `log_mastery` when you see strengths or misconceptions.
4. **Inspect before patching**: call `get_explainer` before `patch_explainer` so edits keep what already works.
5. **Search first**: if I mention prior notes you cannot see in the outline, call `search_library` before assuming they are missing.
6. **Tool errors are instructions**: if a tool returns `{"ok": false, "error": ...}`, nothing was saved. Apply the exact fix it names and call the tool again.
"##;

/// Render the `[LEARNER PROFILE]` block: the active "brackets" the static prompt refers to.
fn push_learner_profile(prompt: &mut String, profile: Option<&LearnerProfile>) {
    prompt.push_str("\n[LEARNER PROFILE]\n");
    let Some(profile) = profile else {
        prompt.push_str("(no profile available: use sensible defaults and ask only if it blocks the answer)\n");
        return;
    };
    prompt.push_str(&format!(
        "configured={}\nwho: {}\nwhere I live: {}\nwhat I'll use answers for: {}\nlevel: {}\nanswer length (chat only): {}\nsources: {}\nI hate: {}\nrisk: {}\nlanguage: {}\n",
        profile.configured,
        profile.who,
        profile.location,
        profile.use_case,
        profile.level,
        profile.answer_length,
        profile.sources,
        profile.hates,
        profile.risk,
        language_label(&profile.language),
    ));
    push_language_directive(prompt, resolve_locale(&profile.language));
}

fn language_label(raw: &str) -> String {
    let locale = resolve_locale(raw);
    let direction = if locale.rtl { "right-to-left" } else { "left-to-right" };
    format!("{} ({}, {}, {direction})", locale.english, locale.native, locale.code)
}

/// What the language bracket means for everything the tutor writes. Varies with the
/// profile, so it lives after the static prefix and never breaks its cache.
fn push_language_directive(prompt: &mut String, locale: Locale) {
    let (name, code, dir) = (locale.english, locale.code, locale.dir());
    prompt.push_str(&format!(
        "\n[LANGUAGE]\nReply to me in {name}. Write every lesson, quiz, flashcard deck and stepper you build in {name} too: open each explainer with `<html lang=\"{code}\" dir=\"{dir}\">`, and write the visible text inside `<didactum-quiz>`, `<didactum-flashcards>` and `<didactum-stepper>` (questions, options, explanations, card faces, hints, step titles) in {name}. Keep JSON keys, `data-fn` formulas, math notation and code exactly as the Study Kit rules give them: they stay Latin and left-to-right.{}\n",
        if locale.rtl {
            " In this right-to-left page, use logical CSS (`margin-inline-start`, `text-align: start`) instead of left/right, and wrap inline math or code inside sentences in `<bdi dir=\"ltr\">`."
        } else {
            ""
        }
    ));
}

/// Render the `[ACTIVE SYLLABUS]` directory and the filing rules every write tool obeys. It
/// follows the profile, so the static prefix above stays byte-identical for the KV cache.
fn push_syllabus(prompt: &mut String, syllabus: Option<&SyllabusOutline>) {
    let Some(syllabus) = syllabus.filter(|s| !s.subjects.is_empty()) else {
        return;
    };
    prompt.push_str(&format!("\n[ACTIVE SYLLABUS] {}\n", syllabus.name));
    for subject in &syllabus.subjects {
        if subject.topics.is_empty() {
            prompt.push_str(&format!("- {}\n", subject.name));
        } else {
            prompt.push_str(&format!("- {}: {}\n", subject.name, subject.topics.join("; ")));
        }
    }
    prompt.push_str(
        "CATEGORIZATION RULES (create_explainer, create_quiz, create_flashcards, organize_library):\n\
         - ALWAYS set `subject` to one subject name above, spelled exactly (or a subject already in the library tree below), and `topic` to one of its units.\n\
         - NEVER use my question or request as a subject or topic: not \"Why is the sky blue\", not \"Help with my homework\". Map it to its discipline: Physics -> Optics & Waves.\n\
         - Cross-disciplinary request: choose ONE primary subject and put the other disciplines in `tags`.\n\
         - If a tool answers that the category must come from the active syllabus, nothing was saved: pick from this list and call it again.\n",
    );
}

/// Build the full system prompt without a learner profile. See [`build_system_prompt_with_profile`].
pub fn build_system_prompt(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
) -> String {
    build_system_prompt_with_profile(outline, active_explainer, None)
}

/// The system prompt for one turn: [`build_system_prompt_with_profile`], then the full guide of
/// each skill the learner's message activates (progressive disclosure), last of all, so every
/// byte before it is shared with turns that activate nothing.
pub fn build_system_prompt_for_turn(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
    user_text: &str,
) -> String {
    let mut prompt = build_system_prompt_with_profile(outline, active_explainer, profile);
    push_active_skills(&mut prompt, &match_skills(user_text));
    prompt
}

/// Build the full system prompt: invariant core first (for KV prefix caching), then the constant
/// `[SKILLS]` index, the `[LEARNER PROFILE]` brackets, the `[ACTIVE SYLLABUS]` directory, then a
/// deterministic snapshot of the current Subject -> Topic library tree and active explainer context.
pub fn build_system_prompt_with_profile(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
) -> String {
    let mut prompt = String::with_capacity(DIDACTUM_STATIC_SYSTEM_PROMPT.len() + 2048);
    prompt.push_str(DIDACTUM_STATIC_SYSTEM_PROMPT);
    push_skill_index(&mut prompt);
    push_learner_profile(&mut prompt, profile);
    push_syllabus(&mut prompt, outline.syllabus.as_ref());
    prompt.push_str("\n## Current Library Context\n");

    if let Some(stats) = &outline.stats {
        prompt.push_str(&format!(
            "- Library summary: {} explainers across {} subjects, {} flashcards ({} due), average mastery {:.0}%.\n",
            stats.total_explainers,
            stats.total_subjects,
            stats.total_flashcards,
            stats.due_flashcards,
            stats.average_mastery * 100.0
        ));
    }

    if outline.subjects.is_empty() {
        prompt.push_str("- Subject -> Topic tree: (empty — create clean top-level subjects and topics as the learner studies).\n");
    } else {
        prompt.push_str("- Subject -> Topic tree:\n");
        let mut subjects = outline.subjects.clone();
        subjects.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.name.cmp(&b.name)));
        for subject in subjects {
            prompt.push_str(&format!(
                "  - {} ({} explainers)\n",
                subject.name, subject.explainer_count
            ));
            let mut topics = subject.topics;
            topics.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.name.cmp(&b.name)));
            for topic in topics {
                prompt.push_str(&format!(
                    "    - {} ({} explainers, {:.0}% mastery)\n",
                    topic.name,
                    topic.explainer_count,
                    topic.mastery_pct * 100.0
                ));
            }
        }
    }

    if !outline.recent_explainers.is_empty() {
        prompt.push_str("- Recent explainers:\n");
        for item in outline.recent_explainers.iter().take(12) {
            let placement = match (&item.subject_name, &item.topic_name) {
                (Some(s), Some(t)) => format!(" [{s} / {t}]"),
                (Some(s), None) => format!(" [{s}]"),
                _ => String::new(),
            };
            prompt.push_str(&format!(
                "  - id={} slug={} title=\"{}\" kind={} mastery={:.0}%{}\n",
                item.id,
                item.slug,
                item.title,
                item.kind.as_str(),
                item.mastery_score * 100.0,
                placement
            ));
        }
    }

    if let Some(active) = active_explainer {
        prompt.push_str(&format!(
            "- Currently open explainer: id={} slug={} title=\"{}\" kind={} version=v{}\n",
            active.id,
            active.slug,
            active.title,
            active.kind.as_str(),
            active.current_version
        ));
    }

    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitizer::normalize_and_validate_study_kit;

    #[test]
    fn expert_prompt_leads_and_the_profile_follows_the_static_prefix() {
        let prompt = build_system_prompt(&LibraryOutline::default(), None);
        assert!(prompt.starts_with("You are my fact-checked expert with Google in your pocket."));
        assert!(prompt.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        for needle in [
            "STEP 1 • SETUP",
            "STEP 2 • SEARCH FIRST",
            "STEP 3 • NO REFUSALS ON NORMAL QUESTIONS",
            "STEP 4 • MAKE IT MINE",
            "STEP 5 • COMPARE, THEN PICK",
            "NOT IF:",
            "COMMANDS I CAN TYPE",
            "STEP 6 • READ ALL OF IT",
            "STEP 7 • TEST BEFORE YOU SHOW ME",
            "TRUTH RULES (non-negotiable)",
            "DONE WHEN",
            "save_learner_profile",
            "## Two channels, two contracts",
            "NEVER to interactive HTML",
            "Creative Lesson Studio",
            "NEVER reference external CDNs",
        ] {
            assert!(prompt.contains(needle), "missing {needle}");
        }
        assert!(!prompt.contains("#F5F1E8"), "the uniform beige mandate is gone");

        // The profile varies per learner and must never disturb the cached prefix.
        let profile = LearnerProfile { configured: true, who: "nurse, Dallas".into(), ..Default::default() };
        let with = build_system_prompt_with_profile(&LibraryOutline::default(), None, Some(&profile));
        assert!(with.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        assert!(with.contains("[LEARNER PROFILE]\nconfigured=true\nwho: nurse, Dallas"));

        // So must the syllabus: it follows the profile, ahead of the per-turn library snapshot.
        let outline = LibraryOutline {
            syllabus: Some(SyllabusOutline {
                name: "Standard Syllabus".into(),
                subjects: vec![crate::tools::SyllabusOutlineSubject {
                    name: "Physics".into(),
                    topics: vec!["Optics & Waves".into()],
                }],
            }),
            ..Default::default()
        };
        let with = build_system_prompt_with_profile(&outline, None, Some(&profile));
        assert!(with.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        let at = |needle: &str| with.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
        assert!(at("[LEARNER PROFILE]") < at("[ACTIVE SYLLABUS]"));
        assert!(at("- Physics: Optics & Waves") < at("## Current Library Context"));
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
    fn skills_are_indexed_after_the_cached_prefix_and_attached_last_only_when_matched() {
        let outline = LibraryOutline::default();
        let plain = build_system_prompt_with_profile(&outline, None, None);
        let quiet = build_system_prompt_for_turn(&outline, None, None, "What is entropy?");
        assert_eq!(quiet, plain, "an unmatched message adds nothing");
        let index = &plain[DIDACTUM_STATIC_SYSTEM_PROMPT.len()..];
        assert!(index.starts_with("\n[SKILLS]"));
        assert!(index.find("[SKILLS]") < index.find("[LEARNER PROFILE]"));
        assert!(!plain.contains("[ACTIVE SKILL"));

        let deck = build_system_prompt_for_turn(&outline, None, None, "Build a slideshow on Hohmann transfers");
        assert!(deck.starts_with(&plain), "the whole unmatched prompt stays a shared prefix");
        assert!(deck[plain.len()..].starts_with("\n[ACTIVE SKILL: slideshow]\nSLIDESHOW CRAFT"));
    }

    #[test]
    fn the_canonical_kit_examples_in_the_prompt_validate_clean_and_unchanged() {
        let mut checked = 0;
        for tag in ["didactum-quiz", "didactum-flashcards", "didactum-stepper", "didactum-plot"] {
            let start = DIDACTUM_STATIC_SYSTEM_PROMPT
                .lines()
                .find(|l| l.starts_with(&format!("<{tag}")))
                .unwrap_or_else(|| panic!("no canonical {tag} example"));
            let report = normalize_and_validate_study_kit(start);
            assert!(report.errors.is_empty(), "{tag}: {:?}", report.errors);
            assert!(report.warnings.is_empty(), "{tag}: the example is not canonical: {:?}", report.warnings);
            checked += 1;
        }
        assert_eq!(checked, 4);
    }
}
