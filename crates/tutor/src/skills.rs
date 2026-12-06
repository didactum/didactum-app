//! Agent skills: modular craft guides the tutor gets with progressive disclosure.
//!
//! The system prompt carries only a one-line index of every skill. A skill's full guide joins
//! the prompt when the learner's message matches its triggers (no extra model round trip), or
//! when the tutor asks for it with the `load_skill` tool. Both land after the static prompt
//! prefix, so oMLX keeps reusing its KV cache for that prefix.
//!
//! The `slideshow` skill distills slideshow-skill by Eduardo De Bastiani
//! (<https://github.com/eduardo-de-bastiani/slideshow-skill>), used under the MIT License:
//!
//! > Copyright (c) 2026 Eduardo De Bastiani
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a copy of this
//! > software and associated documentation files (the "Software"), to deal in the Software
//! > without restriction, including without limitation the rights to use, copy, modify, merge,
//! > publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons
//! > to whom the Software is furnished to do so, subject to the following conditions: The above
//! > copyright notice and this permission notice shall be included in all copies or substantial
//! > portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.

/// One craft guide the tutor can carry into a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSkill {
    /// Stable id: what `load_skill` takes.
    pub id: &'static str,
    pub title: &'static str,
    /// One line, listed in the always-present skill index.
    pub summary: &'static str,
    /// Lowercase words or phrases; any whole-word hit in the learner's message activates the skill.
    pub triggers: &'static [&'static str],
    /// The full guide, injected only when triggered or loaded.
    pub instructions: &'static str,
}

/// At most this many skills join one turn's prompt.
pub const MAX_ACTIVE_SKILLS: usize = 2;
/// Combined instruction budget for auto-activated skills (characters, roughly 1.2k tokens).
pub const MAX_ACTIVE_SKILL_CHARS: usize = 4800;

const SLIDESHOW: &str = r#"SLIDESHOW CRAFT (adapted from slideshow-skill by Eduardo De Bastiani, MIT License)
Fastest path: call `create_slideshow` with structured slides; it compiles a verified, offline, 16:9 `<didactum-deck>`. Without that tool, write the markup below inside `create_explainer` HTML.
Story first
- Write each slide's one-sentence takeaway before designing it. One main idea per slide; merge or re-purpose adjacent slides that say the same thing. Open with a hook, close with a synthesis.
- One dominant element per slide: a big headline, one key number or one inline SVG diagram, sized to lead at a glance. Never a bullet wall: at most 3 short cues on screen, the rest goes in `notes`.
- Vary layout with the audience's task: `hero` (opener or chapter divider), `split` (claim beside its visual), `diagram` (the visual leads, a caption follows), `compare` (two sides visible together), `quiz` (a self-check), `summary` (closing synthesis). Never three identical layouts in a row; review the deck as thumbnails.
- Palette anchor: one neutral or deep background via `theme` (parchment | chalk | editorial); keep the accent colour for the one thing to look at.
Builds (presenter-paced, manual)
- On entry show the title and the context the slide needs. Each advance has one purpose: `builds` items (or `data-build="1"`, `"2"`... on elements) appear in order on Right/Space/PageDown/click and hide again on Left/PageUp.
- Reveal a label together with the object it names, the evidence before the conclusion, a connector only once both ends are visible.
Diagrams
- Inline `<svg viewBox="0 0 W H">` only, readable from the back row of a 1280x720 stage: labels 20px or more, strokes 3px or more, colours from var(--dk-accent), var(--dk-fg), var(--dk-muted), var(--dk-line). Label directly on the drawing. No scripts, event handlers, external links or `<foreignObject>`.
Type for the farthest seat: headlines up to 8 words, cues up to 12 words. Split a crowded slide instead of shrinking text. Write every visible word in the learner's language.
Markup (only when writing HTML yourself)
<didactum-deck ratio="16:9" theme="chalk"><didactum-slide data-slide-id="why-orbits" data-title="Why orbits" data-layout="hero"><header><p class="dk-eyebrow">Orbital mechanics</p><h1>Falling, and missing</h1></header><aside data-notes><p>Speaker notes.</p></aside></didactum-slide><didactum-slide data-slide-id="two-burns" data-title="Two burns" data-layout="split"><header><h2>Two burns move you up</h2></header><div class="dk-body"><p data-build="1">Burn 1 stretches the orbit</p><p data-build="2">Burn 2 rounds it out</p></div><figure class="dk-visual"><svg viewBox="0 0 400 300">...</svg></figure></didactum-slide></didactum-deck>
Revise surgically: every slide keeps a stable kebab-case `data-slide-id`. To change one slide call `patch_explainer` with `slide_id` and `slide_html` (the complete replacement `<didactum-slide>`) instead of resending the deck; leave every other slide untouched.
The learner presents with Left/Right, Space, PageUp/PageDown, Home/End, G (overview grid), N (speaker notes), F (fullscreen); the deck exports as one offline .html file."#;

const VISUAL_EXPLAINER: &str = r#"VISUAL EXPLAINER CRAFT
- Start from the one intuition the learner should leave with, then build the manipulable that makes it visible: a slider, toggle, drag handle or step button, plus a live readout that ties the number to the picture.
- Pick the lightest primitive: `<didactum-plot>` with `data-params` sliders for functions; inline `<svg>` for geometry, mechanisms and flows; inline `<canvas>` with requestAnimationFrame only for continuous simulation (pause when hidden; show a settled still under prefers-reduced-motion).
- Step-through visual proofs: `<didactum-stepper>` with one `<section data-title>` per move; each step changes one thing and highlights it in var(--dk-accent).
- Predict, play, explain: ask for a prediction before revealing, and show the misconception's outcome beside the correct one.
- Label directly on the visual (no legend to decode), use var(--dk-*) colours so both themes work, keep text at 7:1 contrast or better.
- Close with a 3-question `<didactum-quiz>` aimed at the intuition, not at recalling wording."#;

const SOCRATIC_COACH: &str = r#"SOCRATIC COACH CRAFT
- Diagnose before teaching: ask ONE targeted question whose answer separates the likely misconceptions, then wait for the reply.
- Probe the reasoning, not only the result: "How did you get that?", "What would change if...?", "Where does that rule stop working?"
- When an answer is wrong, name the specific misconception kindly, offer a counterexample, and let the learner repair it before you explain.
- Fade worked examples: a full worked example, then the same structure with one step blank, then a fresh problem solved alone.
- Adapt the pace: two quick correct answers raise the difficulty; a miss gets a smaller step and a hint, never the bare answer.
- One question per chat turn, short. Record strengths and misses with `log_mastery`; turn repeated misses into `create_flashcards`.
- With attached notes, screenshots or live snapshots, anchor each question to what is visible there and cite it."#;

const SLIDE_TO_LESSON: &str = r#"SLIDE-TO-LESSON CRAFT
- Read every attached slide, page or snapshot first. List the core claims, formulas, figures and definitions with their slide or page numbers.
- Reorder for learning, not for the lecture: prerequisites, core idea, worked example, edge cases.
- Rewrite, do not transcribe: one idea per slide, replace dense text with a diagram or a worked example, and keep the lecturer's notation.
- Deliver a study sequence: (1) an interactive `<didactum-deck>` via `create_slideshow` (or an explainer) that cites the source slide in each slide's notes; (2) a targeted `create_quiz` on the claims most likely to be examined; (3) `create_flashcards` for definitions and formulas (SM-2).
- Flag anything unreadable or ambiguous in the source as uncertain instead of guessing.
- Link the pieces with `link_concepts` (deck to quiz: next_step)."#;

/// Every built-in skill, in index order.
pub const BUILTIN_SKILLS: &[AgentSkill] = &[
    AgentSkill {
        id: "slideshow",
        title: "Slideshow",
        summary: "stage-ready 16:9 slide decks: story beats, one dominant visual per slide, manual builds, speaker notes",
        triggers: &[
            "slideshow",
            "slide show",
            "slide deck",
            "slides on",
            "slides about",
            "slides for",
            "make slides",
            "build slides",
            "create slides",
            "presentation",
            "present this",
            "deck",
            "keynote",
            "powerpoint",
        ],
        instructions: SLIDESHOW,
    },
    AgentSkill {
        id: "visual-explainer",
        title: "Visual explainer",
        summary: "interactive SVG simulations, step-through visual proofs and manipulable intuition builders",
        triggers: &[
            "visualize",
            "visualise",
            "visualization",
            "visual proof",
            "simulation",
            "simulate",
            "interactive",
            "animate",
            "animation",
            "diagram",
            "intuition",
            "show me how",
            "explorable",
        ],
        instructions: VISUAL_EXPLAINER,
    },
    AgentSkill {
        id: "socratic-coach",
        title: "Socratic coach",
        summary: "diagnostic questioning, misconception probing, worked-example fading and adaptive pacing",
        triggers: &[
            "quiz me",
            "test me",
            "drill me",
            "coach me",
            "socratic",
            "ask me questions",
            "help me understand",
            "i don't get",
            "i dont get",
            "i don't understand",
            "i dont understand",
            "confused",
            "misconception",
            "check my reasoning",
            "check my answer",
            "walk me through",
        ],
        instructions: SOCRATIC_COACH,
    },
    AgentSkill {
        id: "slide-to-lesson",
        title: "Slide to lesson",
        summary: "turns uploaded lecture slides, PDFs or screen snapshots into a deck or explainer plus quiz and flashcards",
        triggers: &[
            "these slides",
            "my slides",
            "lecture slides",
            "uploaded slides",
            "the slides",
            "these notes",
            "my notes",
            "lecture notes",
            "this pdf",
            "these pdfs",
            "screenshot",
            "snapshot",
            "study guide",
            "turn these",
            "turn this",
        ],
        instructions: SLIDE_TO_LESSON,
    },
];

/// Every built-in skill, in index order.
pub fn all_skills() -> &'static [AgentSkill] {
    BUILTIN_SKILLS
}

/// The skill with this id (trimmed, case-insensitive).
pub fn find_skill(id: &str) -> Option<&'static AgentSkill> {
    let wanted = id.trim();
    BUILTIN_SKILLS.iter().find(|s| s.id.eq_ignore_ascii_case(wanted))
}

/// `phrase` occurs in `haystack` (already lowercase) with no letter or digit glued to either end.
fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    haystack.match_indices(phrase).any(|(at, _)| {
        !word(haystack[..at].chars().next_back()) && !word(haystack[at + phrase.len()..].chars().next())
    })
}

/// The skills a learner message activates: ranked by how many distinct triggers hit (ties keep
/// index order), at most [`MAX_ACTIVE_SKILLS`], within [`MAX_ACTIVE_SKILL_CHARS`]. One lowercase
/// pass and plain substring checks: no regex, no model call.
pub fn match_skills(message: &str) -> Vec<&'static AgentSkill> {
    let text = message.to_lowercase();
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    let mut scored: Vec<(usize, usize, &'static AgentSkill)> = BUILTIN_SKILLS
        .iter()
        .enumerate()
        .filter_map(|(order, skill)| {
            let hits = skill.triggers.iter().filter(|t| contains_phrase(&text, t)).count();
            (hits > 0).then_some((hits, order, skill))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut budget = MAX_ACTIVE_SKILL_CHARS;
    let mut active = Vec::new();
    for (_, _, skill) in scored {
        if active.len() == MAX_ACTIVE_SKILLS || skill.instructions.len() > budget {
            continue;
        }
        budget -= skill.instructions.len();
        active.push(skill);
    }
    active
}

/// The always-present skill index: one line per skill. Constant, so it never disturbs caching.
pub fn push_skill_index(prompt: &mut String) {
    prompt.push_str(
        "\n[SKILLS] Craft guides: a matching guide is attached at the end of this prompt automatically; load any other with `load_skill` (skill_id, or \"list\").\n",
    );
    for skill in BUILTIN_SKILLS {
        prompt.push_str(&format!("- {}: {}\n", skill.id, skill.summary));
    }
}

/// Append the full guides of `skills`, the most turn-specific text, at the very end.
pub fn push_active_skills(prompt: &mut String, skills: &[&AgentSkill]) {
    for skill in skills {
        prompt.push_str(&format!("\n[ACTIVE SKILL: {}]\n{}\n", skill.id, skill.instructions));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_triggers_lowercase_and_budget_holds_any_pair() {
        for (i, skill) in BUILTIN_SKILLS.iter().enumerate() {
            assert!(BUILTIN_SKILLS[i + 1..].iter().all(|o| o.id != skill.id), "{}", skill.id);
            for trigger in skill.triggers {
                assert_eq!(*trigger, trigger.to_lowercase(), "{}: {trigger}", skill.id);
            }
            assert!(!skill.summary.contains('\n'), "{}: the summary is one line", skill.id);
            for other in BUILTIN_SKILLS {
                if other.id != skill.id {
                    assert!(skill.instructions.len() + other.instructions.len() <= MAX_ACTIVE_SKILL_CHARS);
                }
            }
        }
    }

    #[test]
    fn whole_words_only() {
        assert!(contains_phrase("make a deck, please", "deck"));
        assert!(!contains_phrase("the deckhand", "deck"));
        assert!(!contains_phrase("a sundeck", "deck"));
        assert!(match_skills("Tell me about decking boards").is_empty());
    }
}
