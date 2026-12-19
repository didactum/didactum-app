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

use std::path::Path;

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
/// Maximum file size accepted for a hot-loaded `skills/*.md` overlay file (16 KiB).
pub const MAX_HOT_SKILL_FILE_BYTES: usize = 16 * 1024;
/// Maximum character length of a hot-loaded skill's instruction body.
pub const MAX_HOT_SKILL_INSTRUCTIONS_CHARS: usize = 3600;
/// Maximum number of hot-loaded overlay skills accepted from `<hot_active>/skills/*.md`.
pub const MAX_HOT_SKILLS: usize = 16;
/// Maximum number of triggers per hot-loaded skill.
pub const MAX_HOT_SKILL_TRIGGERS: usize = 32;
const MAX_HOT_SKILL_SUMMARY_CHARS: usize = 240;

/// Owned representation of a built-in or hot-loaded agent skill inside [`SkillRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSpec {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub triggers: Vec<String>,
    pub instructions: String,
    pub is_builtin: bool,
}

impl From<&AgentSkill> for SkillSpec {
    fn from(s: &AgentSkill) -> Self {
        Self {
            id: s.id.to_string(),
            title: s.title.to_string(),
            summary: s.summary.to_string(),
            triggers: s.triggers.iter().map(|t| (*t).to_string()).collect(),
            instructions: s.instructions.to_string(),
            is_builtin: true,
        }
    }
}

/// Layered skill registry: deterministic `BUILTIN_SKILLS` first, plus optional verified
/// `<hot_active>/skills/*.md` overlays (bounded in size, symlink-free, and disabled for
/// untrusted directories in Kiosk Mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRegistry {
    skills: Vec<SkillSpec>,
}

impl Default for SkillRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl SkillRegistry {
    /// Returns a registry containing only `BUILTIN_SKILLS` in deterministic index order.
    pub fn builtin() -> Self {
        Self {
            skills: BUILTIN_SKILLS.iter().map(SkillSpec::from).collect(),
        }
    }

    /// Loads `BUILTIN_SKILLS` first (deterministic order), then optionally layers verified
    /// `*.md` skills from `hot_skills_dir`.
    ///
    /// Security invariants:
    /// - When `kiosk_active` is `true` and `verified_hot_dir` is `false`, the overlay directory
    ///   is ignored completely.
    /// - Symlinks, non-regular files, and files exceeding [`MAX_HOT_SKILL_FILE_BYTES`] are skipped.
    /// - Files are sorted deterministically by filename before layering.
    pub fn load_layered(
        hot_skills_dir: Option<&Path>,
        verified_hot_dir: bool,
        kiosk_active: bool,
    ) -> Self {
        let mut registry = Self::builtin();
        if kiosk_active && !verified_hot_dir {
            return registry;
        }
        let Some(dir) = hot_skills_dir else {
            return registry;
        };
        let Ok(dir_meta) = std::fs::symlink_metadata(dir) else {
            return registry;
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return registry;
        }
        let Ok(canonical_dir) = dir.canonicalize() else {
            return registry;
        };
        let Ok(read_dir) = std::fs::read_dir(&canonical_dir) else {
            return registry;
        };

        let mut entries: Vec<(String, std::path::PathBuf)> = read_dir
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let ext = path.extension().and_then(|e| e.to_str())?;
                if !ext.eq_ignore_ascii_case("md") {
                    return None;
                }
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((name, path))
            })
            .collect();
        entries.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()).then(a.0.cmp(&b.0)));

        let mut loaded_hot = 0usize;
        for (_, path) in entries {
            if loaded_hot >= MAX_HOT_SKILLS {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink()
                || !meta.is_file()
                || meta.len() > MAX_HOT_SKILL_FILE_BYTES as u64
            {
                continue;
            }
            let Ok(canonical_file) = path.canonicalize() else {
                continue;
            };
            if !canonical_file.starts_with(&canonical_dir) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&canonical_file) else {
                continue;
            };
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("hot-skill");
            let Some(spec) = parse_skill_markdown(stem, &content) else {
                continue;
            };
            if let Some(existing) = registry
                .skills
                .iter_mut()
                .find(|s| s.id.eq_ignore_ascii_case(&spec.id))
            {
                *existing = spec;
            } else {
                registry.skills.push(spec);
            }
            loaded_hot += 1;
        }
        registry
    }

    pub fn all(&self) -> &[SkillSpec] {
        &self.skills
    }

    pub fn find(&self, id: &str) -> Option<&SkillSpec> {
        let wanted = id.trim();
        let wanted_slug = slugify_skill_id(wanted);
        self.skills.iter().find(|s| {
            s.id.eq_ignore_ascii_case(wanted)
                || (!wanted_slug.is_empty() && slugify_skill_id(&s.id) == wanted_slug)
        })
    }

    pub fn match_message(&self, message: &str) -> Vec<&SkillSpec> {
        let text = message.to_lowercase();
        let text = text.replace(['\u{2019}', '\u{2018}'], "'");
        let mut scored: Vec<(usize, usize, &SkillSpec)> = self
            .skills
            .iter()
            .enumerate()
            .filter_map(|(order, skill)| {
                let hits = skill
                    .triggers
                    .iter()
                    .filter(|t| contains_phrase(&text, t))
                    .count();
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

    pub fn push_active_skills(&self, prompt: &mut String, skills: &[&SkillSpec]) {
        for skill in skills {
            prompt.push_str(&format!(
                "\n[ACTIVE SKILL: {}]\n{}\n",
                skill.id, skill.instructions
            ));
        }
    }
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}

fn slugify_skill_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Parses a hot-loadable Markdown skill file with simple YAML frontmatter (`name`/`summary`/
/// `triggers` + optional `id`) followed by bounded Markdown instructions.
pub fn parse_skill_markdown(filename_stem: &str, raw: &str) -> Option<SkillSpec> {
    if raw.len() > MAX_HOT_SKILL_FILE_BYTES {
        return None;
    }
    let normalized = raw.replace("\r\n", "\n");
    let mut lines = normalized.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }

    let mut id_raw: Option<String> = None;
    let mut name_raw: Option<String> = None;
    let mut summary_raw: Option<String> = None;
    let mut triggers: Vec<String> = Vec::new();
    let mut in_triggers_list = false;
    let mut closed = false;

    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            closed = true;
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if in_triggers_list {
            if let Some(item) = trimmed.strip_prefix('-') {
                let trig = unquote_yaml(item).to_lowercase();
                if !trig.is_empty() && triggers.len() < MAX_HOT_SKILL_TRIGGERS {
                    triggers.push(trig);
                }
                continue;
            }
            in_triggers_list = false;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key_lc = key.trim().to_ascii_lowercase();
        let val_trim = val.trim();
        match key_lc.as_str() {
            "id" => {
                let v = unquote_yaml(val_trim);
                if !v.is_empty() {
                    id_raw = Some(v);
                }
            }
            "name" | "title" => {
                let v = unquote_yaml(val_trim);
                if !v.is_empty() {
                    name_raw = Some(v);
                }
            }
            "summary" => {
                let v = unquote_yaml(val_trim)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !v.is_empty() {
                    summary_raw = Some(v.chars().take(MAX_HOT_SKILL_SUMMARY_CHARS).collect());
                }
            }
            "triggers" => {
                if val_trim.is_empty() {
                    in_triggers_list = true;
                } else if val_trim.starts_with('[') && val_trim.ends_with(']') {
                    let inner = &val_trim[1..val_trim.len() - 1];
                    for part in inner.split(',') {
                        let trig = unquote_yaml(part).to_lowercase();
                        if !trig.is_empty() && triggers.len() < MAX_HOT_SKILL_TRIGGERS {
                            triggers.push(trig);
                        }
                    }
                } else {
                    for part in val_trim.split(',') {
                        let trig = unquote_yaml(part).to_lowercase();
                        if !trig.is_empty() && triggers.len() < MAX_HOT_SKILL_TRIGGERS {
                            triggers.push(trig);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !closed {
        return None;
    }

    let body: String = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    if body.is_empty() || body.chars().count() > MAX_HOT_SKILL_INSTRUCTIONS_CHARS {
        return None;
    }

    let title = name_raw?;
    let summary = summary_raw?;
    let id = slugify_skill_id(id_raw.as_deref().unwrap_or(filename_stem));
    if id.is_empty() || id.eq_ignore_ascii_case("list") {
        return None;
    }
    if triggers.is_empty() {
        return None;
    }

    Some(SkillSpec {
        id,
        title,
        summary,
        triggers,
        instructions: body,
        is_builtin: false,
    })
}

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
- Adapt the pace: two quick correct answers raise the difficulty; a miss gets a smaller step and a hint, never the bare answer — even on an explicit solution request after two hinted attempts, keep the final step faded for the learner.
- Never hand over the exact problem answer or final solution directly on captured selections or homework problems; guide step-by-step with one focused question.
- One question per chat turn, short. Record strengths and misses with `log_mastery`; turn repeated misses into `create_flashcards`.
- With attached notes, screenshots or live snapshots, anchor each question to what is visible there and cite it."#;

const SLIDE_TO_LESSON: &str = r#"SLIDE-TO-LESSON CRAFT
- Read every attached slide, page or snapshot first. List the core claims, formulas, figures and definitions with their slide or page numbers.
- Reorder for learning, not for the lecture: prerequisites, core idea, worked example, edge cases.
- Rewrite, do not transcribe: one idea per slide, replace dense text with a diagram or a worked example, and keep the lecturer's notation.
- Deliver a study sequence: (1) an interactive `<didactum-deck>` via `create_slideshow` (or an explainer) that cites the source slide in each slide's notes; (2) a targeted `create_quiz` on the claims most likely to be examined; (3) `create_flashcards` for definitions and formulas (SM-2).
- Flag anything unreadable or ambiguous in the source as uncertain instead of guessing.
- Link the pieces with `link_concepts` (deck to quiz: next_step)."#;

const LEARNING_GAME: &str = r#"LEARNING GAME & CREATIVE VEHICLE CRAFT
Build a playable game where the mechanic IS the concept, never trivia on a generic skin.
- Match the vehicle to subject and energy: Arcade Action (defender/runner/catcher for algebra, classification, reflex); Physics/Trajectory (lander/slingshot/circuits for kinematics, vectors, waves); Puzzle-Socket Builder (snap equations/molecules/code for proofs, stoichiometry, syntax); Mystery/Detective (clue board/timeline for history, biology, debugging); Resource Sim (balance variables for economics, ecology, civics); Boss-Battle Review (3 waves + synthesis boss).
- Full-stage responsive viewport: place the stage above the fold inside `<section class="dk-wide dk-lab dk-game">` with ONE slim `.dk-game-hud` bar (`Score · Wave · Lives · Streak` + `Mute` + `Restart`) above `<canvas class="dk-canvas">`. Size canvas from `canvas.parentElement.clientWidth` via `ResizeObserver` (`width: 100%`) and draw all sprites, text and centered `Play Again` (`R`) overlay from live `w, h`—never hard-code fixed widths like 900px.
- Tactile loop: `requestAnimationFrame` (`dt <= 0.05`), DPR-scaled `<canvas tabindex="0">`, keyboard (`A`/`D`/arrows, `Space`, `1-3`, `R`) + pointer/touch, `e.preventDefault()` on `Space`/arrows, hit flash/particles, optional `AudioContext` SFX on user click/key with Mute, `--dk-*` tokens (`>= 7:1` contrast).
- Diagnostic loop: on a miss, flash a 1-line counterexample (`2(x+6) = 2x+12, not 2x+6`), escalate 3 waves, place a 3-question `<didactum-quiz>` below, file as `kind: "lesson"`."#;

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
            "guide me",
            "solve this",
            "without giving away",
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
    AgentSkill {
        id: "learning-game",
        title: "Learning Game & Creative Vehicle",
        summary: "playable arcade, puzzle, physics, detective and boss-battle games where the core mechanic teaches the concept",
        triggers: &[
            "video game",
            "arcade",
            "game",
            "mini-game",
            "minigame",
            "boss battle",
            "boss fight",
            "quest",
            "mission",
            "escape room",
            "detective",
            "mystery",
            "adventure",
            "gamify",
            "level up",
            "high score",
            "make it fun",
            "more fun",
            "something fun",
            "bored",
            "boring",
            "play a",
            "challenge me",
            "turn this into a",
            "different way",
            "creative way",
            "surprise me",
            "worksheet",
            "practice",
            "boss",
            "even better",
            "more interactive",
        ],
        instructions: LEARNING_GAME,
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

    #[test]
    fn layered_registry_loads_hot_markdown_skills_respects_bounds_and_kiosk_gate() {
        let dir = std::env::temp_dir().join(format!("didactum-hot-skills-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp skills dir");

        // Valid skill with inline trigger array.
        std::fs::write(
            dir.join("01-lab-report.md"),
            "---\nname: Lab Report Coach\nsummary: Guides experimental design and error bars\ntriggers: [lab report, error bars, uncertainty propagation]\n---\nLAB REPORT CRAFT\n- State hypothesis, apparatus, uncertainty propagation, and residuals.\n",
        )
        .expect("write lab-report");

        // Valid skill with YAML list triggers.
        std::fs::write(
            dir.join("02-code-trace.md"),
            "---\nid: code-tracer\nname: Code Tracer\nsummary: Walks through state tables line by line\ntriggers:\n  - trace this code\n  - dry run\n---\nCODE TRACE CRAFT\n- Show a variable state table before running.\n",
        )
        .expect("write code-trace");

        // Oversized skill (> MAX_HOT_SKILL_FILE_BYTES) must be rejected.
        let huge_body = "x".repeat(MAX_HOT_SKILL_FILE_BYTES + 128);
        std::fs::write(
            dir.join("03-too-big.md"),
            format!("---\nname: Huge\nsummary: Too big\ntriggers: [huge]\n---\n{huge_body}\n"),
        )
        .expect("write too-big");

        // Untrusted directory in Kiosk Mode MUST be ignored!
        let kiosk_untrusted = SkillRegistry::load_layered(Some(&dir), false, true);
        assert_eq!(kiosk_untrusted.all().len(), BUILTIN_SKILLS.len());
        assert!(kiosk_untrusted.find("01-lab-report").is_none());

        // Verified hot bundle directory loads even in Kiosk Mode, keeping BUILTIN_SKILLS first in deterministic order.
        let verified = SkillRegistry::load_layered(Some(&dir), true, true);
        let ids: Vec<&str> = verified.all().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            &ids[..BUILTIN_SKILLS.len()],
            &["slideshow", "visual-explainer", "socratic-coach", "slide-to-lesson", "learning-game"],
            "BUILTIN_SKILLS must stay first in deterministic order"
        );
        assert_eq!(&ids[BUILTIN_SKILLS.len()..], &["01-lab-report", "code-tracer"]);
        assert!(verified.find("03-too-big").is_none(), "oversized file must be rejected");

        let matched = verified.match_message("Help me write my lab report with error bars");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "01-lab-report");

        let matched2 = verified.match_message("Let's dry run this loop");
        assert_eq!(matched2.len(), 1);
        assert_eq!(matched2[0].id, "code-tracer");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repo_hot_skills_load_cleanly_within_budget_and_activate_expected_guides() {
        let skills_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        assert!(skills_dir.is_dir(), "repo skills/ directory must exist at {}", skills_dir.display());

        let md_files: Vec<String> = std::fs::read_dir(&skills_dir)
            .expect("read repo skills/")
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension().and_then(|s| s.to_str())?;
                ext.eq_ignore_ascii_case("md").then(|| {
                    p.file_name()
                        .expect("file name")
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .collect();
        assert!(md_files.len() >= 5, "expected at least 5 repo hot skills, found {:?}", md_files);

        let registry = SkillRegistry::load_layered(Some(&skills_dir), true, false);
        let hot_skills: Vec<&SkillSpec> = registry.all().iter().filter(|s| !s.is_builtin).collect();
        assert_eq!(
            hot_skills.len(),
            md_files.len(),
            "every skills/*.md file must parse and load cleanly without being skipped (files: {:?}, loaded hot ids: {:?})",
            md_files,
            hot_skills.iter().map(|s| s.id.as_str()).collect::<Vec<_>>()
        );

        for expected_id in ["lesson", "visual-explainer", "interactive-lab", "slideshow", "slide-to-lesson", "learning-game", "teach-back"] {
            let spec = registry
                .find(expected_id)
                .unwrap_or_else(|| panic!("expected hot skill '{expected_id}' to be loaded"));
            assert!(!spec.is_builtin, "expected '{expected_id}' to come from repo skills/*.md overlay");
        }

        for skill in &hot_skills {
            let char_len = skill.instructions.chars().count();
            assert!(
                char_len <= 2350,
                "hot skill '{}' body is {} chars (must be <= 2350 so any two fit inside MAX_ACTIVE_SKILL_CHARS)",
                skill.id,
                char_len
            );
            assert!(
                skill.instructions.len() <= 2350,
                "hot skill '{}' body is {} bytes (must be <= 2350 so any two fit inside MAX_ACTIVE_SKILL_CHARS)",
                skill.id,
                skill.instructions.len()
            );
            assert!(
                !skill.summary.is_empty()
                    && skill.summary.chars().count() <= MAX_HOT_SKILL_SUMMARY_CHARS
                    && !skill.summary.contains('\n'),
                "hot skill '{}' summary must be single-line and <= {} chars",
                skill.id,
                MAX_HOT_SKILL_SUMMARY_CHARS
            );
            assert!(
                !skill.triggers.is_empty() && skill.triggers.len() <= MAX_HOT_SKILL_TRIGGERS,
                "hot skill '{}' must have 1..={} triggers",
                skill.id,
                MAX_HOT_SKILL_TRIGGERS
            );
            for trigger in &skill.triggers {
                assert_eq!(
                    *trigger,
                    trigger.to_lowercase(),
                    "hot skill '{}' trigger '{}' must be lowercase",
                    skill.id,
                    trigger
                );
            }
        }

        // Any pair of distinct skills in the layered registry must fit within MAX_ACTIVE_SKILL_CHARS.
        for (i, a) in registry.all().iter().enumerate() {
            for b in &registry.all()[i + 1..] {
                assert!(
                    a.instructions.len() + b.instructions.len() <= MAX_ACTIVE_SKILL_CHARS,
                    "pair ('{}' {}B, '{}' {}B) exceeds MAX_ACTIVE_SKILL_CHARS ({})",
                    a.id,
                    a.instructions.len(),
                    b.id,
                    b.instructions.len(),
                    MAX_ACTIVE_SKILL_CHARS
                );
            }
        }

        let lesson_hits: Vec<&str> = registry
            .match_message("teach me a lesson on photosynthesis")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            lesson_hits.contains(&"lesson"),
            "expected 'lesson' to activate for lesson prompt, got {:?}",
            lesson_hits
        );

        let teach_back: Vec<&str> = registry
            .match_message("/teach-back Heat: I keep thinking cold flows in")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(teach_back.first(), Some(&"teach-back"), "got {teach_back:?}");

        let lab_hits: Vec<&str> = registry
            .match_message("build an animated mini-video simulation of orbits")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            lab_hits.contains(&"interactive-lab"),
            "expected 'interactive-lab' to activate for animation prompt, got {:?}",
            lab_hits
        );
        assert!(
            lab_hits.contains(&"visual-explainer"),
            "expected 'visual-explainer' to co-activate for simulation prompt, got {:?}",
            lab_hits
        );

        let slide_hits: Vec<&str> = registry
            .match_message("create a slideshow on cellular respiration")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            slide_hits.contains(&"slideshow"),
            "expected 'slideshow' to activate for slideshow prompt, got {:?}",
            slide_hits
        );

        let game_hits: Vec<&str> = registry
            .match_message("this is good. keep it. but make a new one that's a true video game.")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            game_hits.contains(&"learning-game"),
            "expected 'learning-game' to activate for video game prompt, got {:?}",
            game_hits
        );

        let creative_hits: Vec<&str> = registry
            .match_message("I'm bored of flashcards, teach this a different way like a detective mystery")
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert!(
            creative_hits.contains(&"learning-game"),
            "expected 'learning-game' to activate for creative/boredom signals, got {:?}",
            creative_hits
        );
    }
}
