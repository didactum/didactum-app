//! Unified 1-round-trip discovery (`find(need)`) across Stage `@form`s and Didactum craft
//! playbooks.
//!
//! Strictly excludes `app_control` cards and `record` schemas so `find` remains purely focused on
//! specialized expression forms and teaching craft.

use stage::form::FormCard;
use stage::{registry, Registry, Senses};

const PACKS_MD: &str = include_str!("../../../skills/packs.md");
const SOUND_MD: &str = include_str!("../../../skills/sound.md");
const KIT_MD: &str = include_str!("../../../skills/kit.md");
const COACH_MD: &str = include_str!("../../../skills/coach.md");
const MATERIAL_MD: &str = include_str!("../../../skills/material.md");
const SLIDESHOW_MD: &str = include_str!("../../../skills/slideshow.md");

const MAX_FAMILY_FULL_CARDS: usize = 2;
const MAX_OTHER_MATCHES: usize = 4;

/// A built-in craft playbook compiled from `skills/<id>.md`.
#[derive(Debug, Clone, Copy)]
pub struct CraftPlaybook {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub keywords: &'static [&'static str],
    pub raw_markdown: &'static str,
}

impl CraftPlaybook {
    pub fn body(&self) -> &'static str {
        extract_body(self.raw_markdown)
    }

    pub fn formatted(&self) -> String {
        format!(
            "[playbook:{}] {}\n{}\n\n{}",
            self.id,
            self.title,
            self.summary,
            self.body()
        )
    }
}

pub const CRAFT_PLAYBOOKS: &[CraftPlaybook] = &[
    CraftPlaybook {
        id: "packs",
        title: "Stage Packs & Registered Forms",
        summary: "Registered @form blocks for board, math, math.lab, mermaid, svg, plot, html, kinetic, motion, stack, arch.k8s, audio.strudel, chem.molecule, cutaway, haptics.motif, sculpt, shader.wave, and study.quiz.",
        keywords: &[
            "packs", "forms", "stage", "blocks", "registered", "syntax",
            "math", "mermaid", "flowchart", "svg", "plot", "chart", "html", "music",
            "kinetic", "motion", "animation", "spiral", "phyllotaxis", "orbit", "bars",
            "stack", "3d", "2.5d", "cross", "section", "cutaway", "volume", "revolution", "strata", "contour",
        ],
        raw_markdown: PACKS_MD,
    },
    CraftPlaybook {
        id: "sound",
        title: "Sound, Rhythm & Word-Anchored Cues",
        summary: "Stage earcons (sound rise|fall), @audio.strudel note cycles, @kinetic beat-locked reactive motion, music staff/melody cues, @haptics.motif cues, and @anchor word timing.",
        keywords: &[
            "sound", "earcon", "anchor", "voice", "rhythm", "audio", "haptics",
            "cue", "narration", "music", "melody", "chord", "staff",
            "kinetic", "reactive", "bpm", "beat",
        ],
        raw_markdown: SOUND_MD,
    },
    CraftPlaybook {
        id: "kit",
        title: "Study Kit Interactive Widgets & Games",
        summary: "Offline HTML Study Kit lessons, labs, quizzes, flashcards, and playable canvas mini-games.",
        keywords: &["kit", "game", "arcade", "mini-game", "playable", "widget", "lab", "flashcards", "interactive"],
        raw_markdown: KIT_MD,
    },
    CraftPlaybook {
        id: "slideshow",
        title: "16:9 Slide Decks & Manual Builds",
        summary: "16:9 visual slide decks with manual step builds and surgical slide edits.",
        keywords: &["slideshow", "slides", "deck", "presentation", "16:9"],
        raw_markdown: SLIDESHOW_MD,
    },
    CraftPlaybook {
        id: "coach",
        title: "Socratic Coach & Teach-Back",
        summary: "Diagnostic questioning, teach-back, misconception counterexamples, and fading worked examples.",
        keywords: &["coach", "socratic", "teach-back", "fading", "worked", "hint", "misconception", "pedagogy"],
        raw_markdown: COACH_MD,
    },
    CraftPlaybook {
        id: "material",
        title: "Turning Notes, Slides & PDFs Into Lessons",
        summary: "Structuring learner-supplied slides, notes, and PDFs into interactive sheets.",
        keywords: &["material", "pdf", "notes", "slides", "ingest", "document", "homework", "chapter"],
        raw_markdown: MATERIAL_MD,
    },
];

fn extract_body(raw: &'static str) -> &'static str {
    let mut fences = 0usize;
    let mut offset = 0usize;
    for line in raw.split_inclusive('\n') {
        offset += line.len();
        if line.trim() == "---" {
            fences += 1;
            if fences == 2 {
                return raw[offset..].trim();
            }
        }
    }
    raw.trim()
}

/// Unified 1-round-trip lookup across Stage `@form`s AND craft playbooks.
///
/// Returns the full syntax card + working example (or playbook body) for the top match in one
/// call, plus compact summaries of runner-ups. Never returns `app_control` or `record` schemas.
pub fn find_unified(need: &str, caps: Senses) -> String {
    let reg = registry();
    let trimmed = need.trim();
    if trimmed.is_empty() {
        return format_directory(reg, caps);
    }

    let lower = trimmed.to_ascii_lowercase();

    // 1. Exact Stage @form id or short name (e.g. "arch.k8s", "k8s", "shader.wave", "molecule").
    let stripped_at = lower.strip_prefix('@').unwrap_or(&lower);
    if let Some(form) = reg.get(stripped_at) {
        if form.card().senses.within(caps) {
            let mut out = Registry::card_text(form.card());
            if let Some(pb) = related_playbook_for_form(form.card().id) {
                out.push_str(&format!(
                    "\nRelated playbook: playbook:{} — {}",
                    pb.id, pb.summary
                ));
            }
            return out.trim_end().to_string();
        }
    }

    // 2. Exact craft playbook id (e.g. "coach", "playbook:sound", "slideshow", "kit").
    let pb_key = lower.strip_prefix("playbook:").unwrap_or(&lower);
    if let Some(pb) = CRAFT_PLAYBOOKS.iter().find(|p| p.id == pb_key) {
        return pb.formatted();
    }

    // 3. Exact Stage form family (e.g. "arch", "audio", "chem", "haptics", "shader", "study").
    let family_cards: Vec<&FormCard> = reg.cards(caps).filter(|c| c.family() == stripped_at).collect();
    if !family_cards.is_empty() {
        let mut out = String::new();
        for card in family_cards.iter().take(MAX_FAMILY_FULL_CARDS) {
            out.push_str(&Registry::card_text(card));
            out.push('\n');
        }
        if family_cards.len() > MAX_FAMILY_FULL_CARDS {
            out.push_str("More in family:\n");
            for card in family_cards
                .iter()
                .skip(MAX_FAMILY_FULL_CARDS)
                .take(MAX_OTHER_MATCHES)
            {
                out.push_str(&format!("@{}: {}\n", card.id, card.when_to_use));
            }
        }
        return out.trim_end().to_string();
    }

    // 4. Unified ranked free-text search across Stage forms AND craft playbooks in 1 round trip.
    let query_words = tokenize(&lower);

    enum Candidate<'a> {
        Form(&'a FormCard),
        Playbook(&'a CraftPlaybook),
    }

    impl<'a> Candidate<'a> {
        fn sort_key(&self) -> &'a str {
            match self {
                Self::Form(c) => c.id,
                Self::Playbook(p) => p.id,
            }
        }

        fn full_text(&self) -> String {
            match self {
                Self::Form(c) => Registry::card_text(c),
                Self::Playbook(p) => p.formatted(),
            }
        }

        fn short_line(&self) -> String {
            match self {
                Self::Form(c) => format!("@{}: {}", c.id, c.when_to_use),
                Self::Playbook(p) => format!("playbook:{}: {}", p.id, p.summary),
            }
        }
    }

    let mut ranked: Vec<(usize, Candidate<'_>)> = Vec::new();

    for card in reg.cards(caps) {
        let key_text = format!("{} {}", card.id, card.keywords.join(" ")).to_ascii_lowercase();
        let key_words = tokenize(&key_text);
        let prose_words = tokenize(&card.when_to_use.to_ascii_lowercase());
        let score = score_words(&query_words, &key_words, &prose_words);
        // Slightly prioritize concrete Stage forms when tied on specialized sensory keywords.
        if score > 0 {
            ranked.push((score * 10 + 1, Candidate::Form(card)));
        }
    }

    for pb in CRAFT_PLAYBOOKS {
        let key_text = format!("{} {} {}", pb.id, pb.title, pb.keywords.join(" ")).to_ascii_lowercase();
        let key_words = tokenize(&key_text);
        let prose_words = tokenize(&pb.summary.to_ascii_lowercase());
        let score = score_words(&query_words, &key_words, &prose_words);
        if score > 0 {
            ranked.push((score * 10, Candidate::Playbook(pb)));
        }
    }

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.sort_key().cmp(b.1.sort_key())));

    if ranked.is_empty() {
        return format!(
            "Nothing matches \"{trimmed}\".\n{}",
            format_directory(reg, caps)
        );
    }

    let mut out = ranked[0].1.full_text();
    if ranked.len() > 1 {
        out.push_str("\nOther matches:\n");
        for (_, cand) in ranked.iter().skip(1).take(MAX_OTHER_MATCHES) {
            out.push_str(&cand.short_line());
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn format_directory(reg: &Registry, caps: Senses) -> String {
    let mut out = String::from("Stage @form families:\n");
    out.push_str(&reg.index(caps));
    out.push_str("\nCraft playbooks:\n");
    for pb in CRAFT_PLAYBOOKS {
        out.push_str(&format!("playbook:{}: {}\n", pb.id, pb.summary));
    }
    out.trim_end().to_string()
}

fn related_playbook_for_form(form_id: &str) -> Option<&'static CraftPlaybook> {
    let pb_id = if form_id.starts_with("audio.") || form_id.starts_with("haptics.") {
        "sound"
    } else if form_id.starts_with("study.") {
        "kit"
    } else {
        "packs"
    };
    CRAFT_PLAYBOOKS.iter().find(|p| p.id == pb_id)
}

fn score_words(query_words: &[String], key_words: &[String], prose_words: &[String]) -> usize {
    query_words
        .iter()
        .map(|w| {
            let exact_key = usize::from(key_words.iter().any(|k| k == w));
            let exact_prose = usize::from(prose_words.iter().any(|p| p == w));
            let stem_key = if exact_key == 0 {
                usize::from(key_words.iter().any(|k| {
                    k.len() >= 3 && w.len() >= 3 && (w.starts_with(k.as_str()) || k.starts_with(w.as_str()))
                }))
            } else {
                0
            };
            2 * exact_key + exact_prose + stem_key
        })
        .sum()
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(str::to_string)
        .collect()
}
