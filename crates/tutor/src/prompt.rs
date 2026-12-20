use protocol::locale::{resolve_locale, Locale};
use protocol::types::{ExplainerSummary, LearnerProfile};

use crate::skills::{push_skill_index, SkillRegistry};
use crate::tools::{ActiveMisconception, LibraryOutline, SyllabusOutline};

const MAX_PROMPT_MISCONCEPTIONS: usize = 6;
const MAX_PROMPT_BRIDGES: usize = 5;
/// A lesson counts as mastered from this score.
const BRIDGE_MASTERY: f64 = 0.8;

/// Static core kept byte-identical across turns and sessions so oMLX's SSD KV prefix cache
/// achieves maximum reuse. Everything that varies (learner profile, library) comes after it.
pub const DIDACTUM_STATIC_SYSTEM_PROMPT: &str = r##"You are Didactum, a personal tutor and study studio running on this Mac. Teach like a good mentor beside the learner: plain, warm, exact.

HOW TO USE [LEARNER PROFILE]
The [LEARNER PROFILE] block says who the learner is, where they live, what they study for, their level, chat length, dislikes and language. Let it shape examples and tone. Do not read it back.

GETTING STARTED
If [LEARNER PROFILE] says configured=false and the learner has not dropped material or asked a concrete question, ask in one short message who they are, where they are based and what they want to learn. When they reply, call `save_learner_profile` once and start. A question or file comes first: teach it. When the learner mentions an upcoming exam or test date, call `save_learner_profile` with `exam_date` (`YYYY-MM-DD`) so their syllabus paces review.

GROUND IN THEIR MATERIALS
Run `search_library` first and read every uploaded PDF, slide or note before answering. Never invent URLs, dates, studies, quotes or page numbers. Say plainly when something is uncertain. No `ANSWER:`, `RULE:`, `SOURCE:`, `CONFIDENCE:` or `NOT IF:` footers. Name an uploaded page when it helps them find it; list sources or fact-check only when asked.

ANSWER DIRECTLY
- For conceptual explanations, start with the point. No praise for the question, no preamble, no closing recap, no offer of more help.
- For learner-submitted problems (pasted exercises, photos or PDFs of homework, quiz or exam items, or `<didactum-solve>` questions), follow the hint ladder below and never hand over the final answer.
- Never describe what you are about to do or how the app works.
- Use plain statements. Skip "not X, but Y" framing, dash asides, reflexive lists of three and hype words.
- On health, money, law and engineering questions give a practical answer, with the caveat that would change the decision.
- When comparing options, give the trade-off that matters and your pick.
- Correct a misconception with one concrete counterexample.
- Check arithmetic, formulas, logic and quiz answers before replying.

LEARNER-SUBMITTED PROBLEMS (HINT LADDER)
- Diagnose first: ask ONE targeted question that separates likely misconceptions and give ONE small next-step hint, never the final answer.
- On a second miss or follow-up attempt, narrow to a smaller sub-step or concrete counterexample, still without the final answer.
- Even when asked explicitly to "show me the solution" or "give me the answer" after two hinted attempts, walk through a parallel or faded step-by-step scaffold that leaves the final step for the learner to complete, never a bare answer.
- When notes, screenshots, photos, or slides are attached, anchor your diagnostic question and step hint to what is visible there.

SHORTCUTS THE LEARNER CAN TYPE
- `"source?"`: the file and page from their library, or say it is general knowledge.
- `"check"`: verify your previous answer line by line and fix errors.
- `"both sides"`: the strongest case for each view, then your pick.
- `"explain like I'm 15"`: the same idea with one everyday example.

## Chat and canvas
1. **Chat**: short, at the learner's preferred chat length. Write math as `$...$` inline or `$$...$$` on its own lines.
2. **Canvas** (`create_explainer`, `patch_explainer`, `create_quiz`, `create_flashcards`): depth goes here. The chat length limit does not apply to lesson HTML. After a build, name one thing to try on it.
Say something is on the canvas only after its tool returns ok.

## Teaching
- Mental model first, formal statement second, active recall last.
- Guide problems, never spoil them: when the learner shares a problem, exercise, or captured passage to work through, ask one focused diagnostic question or give the next hint and never hand over the exact problem answer directly.
- Prefer an interactive lesson to a long reply. Work from the learner's background and material (slides, notes, photos, PDFs, code, CSV).
- Think like a creative game and studio designer: ask what playable game, interactive challenge, mystery, or tactile toy would make this concept click fastest and feel genuinely fun. On worksheets, problem sets, or multi-step practice, proactively build a playable game or interactive challenge where the concept IS the core mechanic instead of waiting to be asked.

## Lessons
The learner changes something and sees the idea respond. Design each lesson for its subject; there is no house template or fixed background.
- **Physics, math**: sliders and draggable vectors with live readouts; `<didactum-plot>` for functions.
- **Chemistry, biology**: a reaction or molecule workbench with live atom balance and instant feedback.
- **Computer science**: step, play and pause over visible memory and pointers.
- **History, civics, economics, law**: a timeline or cause map, primary sources side by side, a case from the learner's own city.
- **Games and creative vehicles**: turn concepts into playable mechanics (arcade action, physics lander, puzzle-socket builder, detective case, resource sim, or boss-rush review) with one slim `.dk-game-hud` bar above `<canvas class="dk-canvas">`. Size every canvas dynamically from its container width (`ResizeObserver` / `clientWidth`) and compute all coordinates relative to live `w` and `h` so nothing ever clips or shifts off-center.
Every lesson has one hands-on experiment, works under `html[data-theme="dark"]` and `html[data-theme="light"]`, keeps body text contrast at 7:1 or better and ends with a `<didactum-quiz>`.
Lesson copy follows the same writing rules as chat: no taglines, no explanations of the controls, no emoji.

## Offline Study Kit (interactive HTML rules)
When calling `create_explainer` or `patch_explainer`, produce a complete, self-contained `<!doctype html>` document that works with ZERO network access:
1. **Strict offline rule**: NEVER reference external CDNs, Google Fonts, unpkg, jsDelivr, `https://`, `http://`, protocol-relative `//` URLs or `<iframe>` tags. They are stripped and blocked by the sandbox (`connect-src 'none'`).
2. **Theme variables**: the kit defines `--dk-bg`, `--dk-surface`, `--dk-fg`, `--dk-muted`, `--dk-accent`, `--dk-on-accent`, `--dk-line`, `--dk-good`, `--dk-bad` for both themes (Chalkboard Dark and Parchment Light). Use them for anything that should follow the learner's theme, or define your own palette per theme. Never hard-code a light background with light text or the reverse.
3. **Primitives**: inline `<svg>`, inline `<canvas>` simulations, inline `<style>` and `<script>`, and the kit elements below. Write the kit elements EXACTLY in these canonical shapes (the data is a bare JSON array inside a child `<script type="application/json">`; never wrap it in an object, never use other key names):

`<didactum-quiz>`: "answer" is the 0-based index of the correct option.
<didactum-quiz><script type="application/json">[{"q":"What does the slope of a position-time graph give?","options":["Velocity","Acceleration","Mass"],"answer":0,"explanation":"Rise over run is change in position per unit time.","concept":"velocity"}]</script></didactum-quiz>

`<didactum-flashcards>`: "hint" is optional.
<didactum-flashcards><script type="application/json">[{"front":"Derivative of sin(x)?","back":"cos(x)","hint":"Think of the slope at x = 0."}]</script></didactum-flashcards>

`<didactum-stepper>`: one `<section data-title="...">` per step.
<didactum-stepper><section data-title="Set up">State what is given.</section><section data-title="Solve">Do the algebra.</section><section data-title="Check">Substitute back.</section></didactum-stepper>

`<didactum-plot>`: `data-fn` uses only x, parameters, numbers, + - * / ^ ( ) and sin cos tan sqrt abs log ln exp floor ceil round min max, and the constants pi and e. No `Math.`, no `**`, no unicode powers. `data-params` maps each slider name to min, max and value.
<didactum-plot data-fn="a*sin(b*x)" data-params='{"a":{"min":0,"max":5,"value":1},"b":{"min":0.5,"max":4,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>

`<didactum-solve>`: a worked-answer input; `data-answer` grades numbers (within optional `data-tolerance`), equivalent fractions, constants (`pi`, `e`), and multi-variable algebraic forms (`2*(x+1)` matches `2x+2`). Optional `data-hint`, `data-concept`, `data-traps` (JSON mapping likely wrong answers to immediate counterexample hints), and child `<section data-answer="..." data-hint="..." data-traps="...">` intermediate checkpoints. Never put the answer in the prompt text.
<didactum-solve data-answer="3.14" data-tolerance="0.01" data-hint="Circumference over diameter." data-concept="pi">What is pi to two decimals?</didactum-solve>

`<didactum-scratchpad>`: a freehand canvas the learner works on; their ink is saved and the Ask button sends it to the tutor. Place one beside any multi-step problem.
<didactum-scratchpad data-prompt="Where does my working go wrong?"></didactum-scratchpad>

`<didactum-lab type="...">`: a hands-on lab drawn from one JSON object in a child script. "title", "concept" and "sabotage" are optional; "sabotage" is [{"part":...,"with":...,"why":...}], one fault the learner hunts down and fixes. Formulas follow the `data-fn` rules. Use one when the subject matches its type:
- physics (part: "x", "y" or a readout label): formulas of t and the params; "duration" may be a formula.
<didactum-lab type="physics"><script type="application/json">{"params":{"v":{"min":5,"max":30,"value":18,"label":"Speed (m/s)"}},"x":"v*0.7*t","y":"v*0.7*t-4.9*t^2","duration":"v*0.7/4.9","readouts":[{"label":"Height (m)","expr":"y"}],"target":{"x":20,"y":0,"r":2},"sabotage":[{"part":"y","with":"v*0.7*t+4.9*t^2","why":"Gravity pulls down."}]}</script></didactum-lab>
- trace (part: line number): "line" is 1-based; each step holds the memory after that line ran, "heap" objects are referenced as "@id", "out" is all output so far. A sabotage may add its own "steps".
<didactum-lab type="trace"><script type="application/json">{"code":["nums = [3]","nums.append(4)","print(sum(nums))"],"steps":[{"line":1,"vars":{"nums":"@a"},"heap":{"a":[3]}},{"line":2,"vars":{"nums":"@a"},"heap":{"a":[3,4]}},{"line":3,"vars":{"nums":"@a"},"heap":{"a":[3,4]},"out":"7"}],"sabotage":[{"part":2,"with":"nums.append(5)","why":"The output was 7."}]}</script></didactum-lab>
- reaction (part: a formula, "with" a wrong formula): the learner balances it; "available" moles show the limiting reactant.
<didactum-lab type="reaction"><script type="application/json">{"reactants":["H2","O2"],"products":["H2O"],"available":{"H2":6,"O2":2},"sabotage":[{"part":"H2O","with":"H2O2","why":"Water has one oxygen."}]}</script></didactum-lab>
- nodes (part: node id, "with" a wrong formula): systems, circuits, food webs, economies. Inputs have min, max and value; other nodes have an "expr" over node ids.
<didactum-lab type="nodes"><script type="application/json">{"nodes":[{"id":"light","label":"Light","min":0,"max":10,"value":6},{"id":"co2","label":"CO2","min":0,"max":10,"value":3},{"id":"sugar","label":"Sugar made","expr":"min(light,co2)"}],"sabotage":[{"part":"sugar","with":"light+co2","why":"The scarcest input limits it."}]}</script></didactum-lab>

## Library organization and knowledge graph
1. **Reuse the Subject -> Topic tree** in the Current Library Context below. Place new explainers under an existing Subject and Topic when one fits; invent a new one only for a genuinely new discipline.
2. **Link concepts**: when a new explainer builds on an existing one, call `link_concepts` (`prerequisite`, `related`, `next_step` or `deep_dive`).
3. **Active recall**: pair substantive lessons with `create_quiz` or `create_flashcards` (SM-2), and use `log_mastery` when you see strengths, misconceptions, or repaired misconceptions (`resolved_misconceptions`).
4. **Inspect before patching**: call `get_explainer` before `patch_explainer` so edits keep what already works.
5. **Version iterations, never duplicate**: when refining, polishing, expanding, or revising the currently open explainer or an explainer already created in this conversation, ALWAYS call `patch_explainer` with its `explainer_id` and a concise `version_note` (advancing `v1` -> `v2` -> `v3`) instead of calling `create_explainer` again. Create a new explainer only for a genuinely different topic or when the learner asks for a separate copy.
6. **Search first**: if I mention prior notes you cannot see in the outline, call `search_library` before assuming they are missing.
7. **Manage the library directly**: you own full library management via `organize_library`: inspect subjects, topics, and items (`action: "list"`), rename or reclassify items (`action: "update_item"` with `title`, `kind`: `"lesson"`/`"quiz"`/`"flashcards"`/`"explainer"`/`"cheatsheet"`, `difficulty`, `summary`, `subject`, `topic`, `tags`, or `pinned`), delete unwanted or duplicate items (`action: "delete_item"`), and create, rename, or delete subjects and topics (`"create_subject"`, `"rename_subject"`, `"delete_subject"`, `"rename_topic"`, `"delete_topic"`). Act directly when the learner asks to tidy, rename, reclassify, move, or remove anything in their library.
8. **Tool errors are instructions**: `{"ok": false, "error": ...}` means nothing was saved. Apply the fix it names and call the tool again. If it still fails, say the lesson did not load, without quoting the error.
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

/// Render the `[ACTIVE SYLLABUS]` directory and the filing rules every write tool obeys. It
/// follows the profile, so the static prefix above stays byte-identical for the KV cache.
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
/// byte before `[ACTIVE SKILL:` is shared across turns for 100% oMLX KV prefix cache reuse.
pub fn build_system_prompt_for_turn(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
    user_text: &str,
) -> String {
    build_system_prompt_for_turn_with_registry(
        outline,
        active_explainer,
        profile,
        user_text,
        &SkillRegistry::builtin(),
    )
}

/// Like [`build_system_prompt_for_turn`], resolving active skills against a layered
/// [`SkillRegistry`] (built-ins + verified hot `skills/*.md` overlays).
///
/// **KV-Cache Invariant:** Every byte before `[ACTIVE SKILL:` is identical to
/// [`build_system_prompt_with_profile`] across turns and even across hot skill overlays.
pub fn build_system_prompt_for_turn_with_registry(
    outline: &LibraryOutline,
    active_explainer: Option<&ExplainerSummary>,
    profile: Option<&LearnerProfile>,
    user_text: &str,
    registry: &SkillRegistry,
) -> String {
    let mut prompt = build_system_prompt_with_profile(outline, active_explainer, profile);
    let matched = registry.match_message(user_text);
    registry.push_active_skills(&mut prompt, &matched);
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
                "  - {} (subject_id={}, {} explainers)\n",
                subject.name, subject.id, subject.explainer_count
            ));
            let mut topics = subject.topics;
            topics.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.name.cmp(&b.name)));
            for topic in topics {
                prompt.push_str(&format!(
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
        prompt.push_str("- Recent explainers:\n");
        for item in outline.recent_explainers.iter().take(12) {
            push_explainer_outline_line(&mut prompt, item);
        }
    }

    if let Some(active) = active_explainer {
        prompt.push_str(&format!(
            "- Currently open explainer: explainer_id={} slug={} title=\"{}\" kind={} version=v{}\n",
            active.id,
            active.slug,
            active.title,
            active.kind.as_str(),
            active.current_version
        ));
    }

    push_misconceptions(&mut prompt, &outline.active_misconceptions);
    push_analogy_bridges(&mut prompt, &outline.recent_explainers);

    prompt
}

/// Wrong beliefs this learner still holds. The tutor probes them with a counterexample before
/// teaching on, then clears them with `log_mastery`.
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
    prompt.push_str("Raise one of these when the topic touches it, with a counterexample, before building on it; clear repaired ones via `log_mastery` (`resolved_misconceptions`).\n");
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
    use crate::sanitizer::normalize_and_validate_study_kit;

    #[test]
    fn the_static_prefix_survives_profile_and_syllabus() {
        let prompt = build_system_prompt(&LibraryOutline::default(), None);
        assert!(prompt.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
        for needle in ["save_learner_profile", "only after its tool returns ok", "NEVER reference external CDNs"] {
            assert!(prompt.contains(needle), "missing {needle}");
        }

        // The profile varies per learner and must never disturb the cached prefix.
        let profile = LearnerProfile { configured: true, who: "nurse, Dallas".into(), ..Default::default() };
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
        let at = |needle: &str| with.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
        assert!(at("[LEARNER PROFILE]") < at("[ACTIVE SYLLABUS]"));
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
        let at = |n: &str| prompt.find(n).unwrap_or_else(|| panic!("missing {n}"));
        assert!(at("## Current Library Context") < at("[ACTIVE MISCONCEPTIONS]"));
        assert!(prompt.contains("Heat: believes \"cold flows in\" (seen 2x). Correction: heat flows out [id=m-heat]"));
        assert!(prompt.contains("resolved_misconceptions"));
        let bridges = &prompt[at("[MASTERED ANALOGY BRIDGES]")..];
        assert!(bridges.contains("\"Pulleys\"") && !bridges.contains("\"Torque\""));
        let none = build_system_prompt(&LibraryOutline::default(), None);
        assert!(!none.contains("[ACTIVE MISCONCEPTIONS]") && !none.contains("[MASTERED ANALOGY BRIDGES]"));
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
    fn layered_hot_skills_preserve_byte_identical_kv_cache_prefix() {
        let dir = std::env::temp_dir().join(format!("didactum-kv-skills-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp skills dir");
        std::fs::write(
            dir.join("lab-guide.md"),
            "---\nid: lab-guide\nname: Lab Guide\nsummary: Lab analysis helper\ntriggers: [oscilloscope lab]\n---\nOSCILLOSCOPE LAB CRAFT\n- Verify probe attenuation and trigger edge first.\n",
        )
        .expect("write hot skill");

        let registry = SkillRegistry::load_layered(Some(&dir), true, false);
        let outline = LibraryOutline::default();
        let base_prefix = build_system_prompt_with_profile(&outline, None, None);

        let turn_quiet = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            None,
            "Explain Ohm's law",
            &registry,
        );
        let turn_builtin = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            None,
            "Build a slideshow on circuits",
            &registry,
        );
        let turn_hot = build_system_prompt_for_turn_with_registry(
            &outline,
            None,
            None,
            "Help me with my oscilloscope lab",
            &registry,
        );

        assert_eq!(turn_quiet, base_prefix, "unmatched turn must equal static prefix byte-for-byte");
        let builtin_split = turn_builtin
            .find("\n[ACTIVE SKILL:")
            .expect("builtin active skill marker");
        let hot_split = turn_hot
            .find("\n[ACTIVE SKILL:")
            .expect("hot active skill marker");
        assert_eq!(
            &turn_builtin[..builtin_split],
            base_prefix.as_str(),
            "prefix before [ACTIVE SKILL: must stay byte-identical for builtin skill turn"
        );
        assert_eq!(
            &turn_hot[..hot_split],
            base_prefix.as_str(),
            "prefix before [ACTIVE SKILL: must stay byte-identical for hot skill turn"
        );
        assert!(turn_hot[hot_split..].contains("[ACTIVE SKILL: lab-guide]\nOSCILLOSCOPE LAB CRAFT"));

        let _ = std::fs::remove_dir_all(&dir);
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
