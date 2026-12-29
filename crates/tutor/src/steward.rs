//! Studio Steward policy: when the app may quietly tidy a learner's library, what it writes, and
//! how it calibrates the learner profile. Pure functions only; the worker, the database and the
//! model call live in the desktop crate.

use protocol::validation::{clip_text, has_unspaced_script, normalized_words};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use protocol::text::{reading_len, sentences as split_sentences};

use crate::reply_json::extract_json_object;

/// Token ceiling for every Steward model call.
pub const MAX_TOKENS: u32 = 350;
/// Quiet time after a tutor turn ends before the Steward may call a model.
pub const POST_TURN_COOLDOWN_SECS: i64 = 30;
/// Model calls per local day.
pub const DAILY_LLM_CAP: u32 = 12;
/// Gap between two Steward passes on one explainer.
pub const EXPLAINER_COOLDOWN_SECS: i64 = 600;
/// Swap in use, on compact Macs, above which no model call starts.
pub const COMPACT_SWAP_LIMIT_MB: u64 = 1536;
/// Memory below this is a compact Mac.
pub const COMPACT_RAM_GB: f64 = 24.0;
/// A quiz below this score earns rescue cards.
pub const RESCUE_BELOW: f64 = 0.7;
/// A quiz at or above this score earns a frontier hint.
pub const FRONTIER_AT: f64 = 0.9;
/// A flashcard that lapsed this often earns a companion card.
pub const LAPSE_AT: i64 = 2;
/// Most cards one rescue writes.
pub const MAX_RESCUE_CARDS: usize = 3;
/// Store key on an explainer holding its warm hint.
pub const HINT_KEY: &str = "steward_hint";
/// Quiz scores kept for calibration.
pub const SCORE_WINDOW: usize = 8;
/// Quiz scores needed before calibration moves anything.
pub const MIN_SCORES: usize = 5;

/// What a finished quiz asks of the Steward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuizOutcome {
    Rescue,
    Frontier,
}

pub fn quiz_outcome(score: f64, missed_concepts: &[String]) -> Option<QuizOutcome> {
    if score < RESCUE_BELOW && !missed_concepts.is_empty() {
        Some(QuizOutcome::Rescue)
    } else if score >= FRONTIER_AT {
        Some(QuizOutcome::Frontier)
    } else {
        None
    }
}

/// How the machine is doing right now.
#[derive(Debug, Clone, Default)]
pub struct Resources {
    pub memory_pressure: Option<String>,
    pub swap_used_mb: Option<u64>,
    pub thermal: Option<String>,
    pub low_power: Option<bool>,
    pub total_ram_gb: f64,
}

/// Everything the gates look at, sampled once per pass.
#[derive(Debug, Clone, Default)]
pub struct Gates {
    /// The local engine is running, not loading, and has a model active. Never a cold load or a swap.
    pub model_ready: bool,
    /// A tutor turn is streaming.
    pub generating: bool,
    /// Teacher Sight is analysing a frame.
    pub sight_analyzing: bool,
    pub now_secs: i64,
    pub last_turn_end_secs: Option<i64>,
    pub llm_calls_today: u32,
    pub resources: Resources,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// The local model writes the cards.
    Model,
    /// Full-text templates write them; no GPU.
    Template,
}

/// Why the model tier is closed, or `None` when it is open.
pub fn model_blocker(g: &Gates) -> Option<&'static str> {
    if !g.model_ready {
        return Some("no warm model");
    }
    if g.generating {
        return Some("tutor turn running");
    }
    if g.sight_analyzing {
        return Some("sight analyzing");
    }
    if g.last_turn_end_secs.is_some_and(|t| g.now_secs - t < POST_TURN_COOLDOWN_SECS) {
        return Some("post-turn cooldown");
    }
    if g.llm_calls_today >= DAILY_LLM_CAP {
        return Some("daily cap");
    }
    let r = &g.resources;
    if matches!(r.memory_pressure.as_deref(), Some("warn" | "critical")) {
        return Some("memory pressure");
    }
    if r.total_ram_gb > 0.0 && r.total_ram_gb < COMPACT_RAM_GB && r.swap_used_mb.is_some_and(|mb| mb >= COMPACT_SWAP_LIMIT_MB) {
        return Some("swap");
    }
    if matches!(r.thermal.as_deref(), Some("serious" | "critical")) {
        return Some("thermal");
    }
    if r.low_power == Some(true) {
        return Some("low power");
    }
    None
}

pub fn choose_tier(g: &Gates) -> Tier {
    if model_blocker(g).is_none() {
        Tier::Model
    } else {
        Tier::Template
    }
}

/// One card the Steward proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardDraft {
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
}

const FRONT_MAX: usize = 200;
const BACK_MAX: usize = 400;

fn sentences(text: &str) -> impl Iterator<Item = &str> {
    split_sentences(text).into_iter().filter(|s| reading_len(s) >= 20)
}

/// Rescue cards without a model: for each missed concept, the lesson's own sentence that names it.
pub fn template_rescue_cards(concepts: &[String], lesson_text: &str) -> Vec<CardDraft> {
    let mut out = Vec::new();
    for concept in concepts {
        if out.len() >= MAX_RESCUE_CARDS {
            break;
        }
        let needle = concept.to_lowercase();
        let Some(sentence) = sentences(lesson_text).find(|s| s.to_lowercase().contains(&needle)) else {
            continue;
        };
        out.push(CardDraft {
            front: clip_text(&format!("What should you remember about {concept}?"), FRONT_MAX),
            back: clip_text(sentence, BACK_MAX),
            hint: None,
        });
    }
    out
}

/// A companion for a card that keeps lapsing: the same fact asked from the other side.
pub fn template_lapse_card(front: &str, back: &str) -> Option<CardDraft> {
    let (front, back) = (clip_text(front, FRONT_MAX), clip_text(back, FRONT_MAX));
    if front.is_empty() || back.is_empty() || back.chars().count() > 160 {
        return None;
    }
    Some(CardDraft { front: format!("{back} — which prompt does this answer?"), back: front, hint: None })
}

pub fn rescue_system_prompt(language: &str) -> String {
    format!(
        "You write spaced-repetition flashcards. Reply in {language} with JSON only: \
         {{\"cards\":[{{\"front\":\"...\",\"back\":\"...\",\"hint\":\"...\"}}]}}. \
         Write at most {MAX_RESCUE_CARDS} cards, one per missed concept, each testing a single idea. \
         Front under 160 characters, back under 300, hint optional."
    )
}

pub fn rescue_user_prompt(title: &str, concepts: &[String], lesson_text: &str) -> String {
    let excerpt = clip_text(lesson_text, 1800);
    format!("Lesson: {title}\nMissed concepts: {}\nLesson text: {excerpt}", concepts.join("; "))
}

/// Cards from a model reply.
pub fn parse_cards(reply: &str) -> Vec<CardDraft> {
    let Some(value) = extract_json_object(reply) else {
        return Vec::new();
    };
    let field = |card: &Value, key: &str| card.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    value
        .get("cards")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|card| {
            Some(CardDraft {
                front: clip_text(&field(card, "front")?, FRONT_MAX),
                back: clip_text(&field(card, "back")?, BACK_MAX),
                hint: field(card, "hint").map(|h| clip_text(&h, FRONT_MAX)),
            })
        })
        .take(MAX_RESCUE_CARDS)
        .collect()
}

/// The prompt a rescue leaves in the chat starters of the explainer.
pub fn rescue_starter(concepts: &[String]) -> String {
    let shown: Vec<&str> = concepts.iter().take(2).map(String::as_str).collect();
    format!("Walk me through {} again with a fresh example.", shown.join(" and "))
}

/// The prompt a strong quiz leaves when no next lesson exists to link.
pub fn frontier_starter(title: &str) -> String {
    format!("I have {title} down. Show me the next idea that builds on it.")
}

/// A wrong belief seen this many times is worth a repair session of its own.
pub const REPAIR_AT: i64 = 2;

/// The prompt the Repair Lab leaves for a belief that keeps coming back.
pub fn repair_starter(concept: &str, wrong_belief: &str) -> String {
    format!("/teach-back {concept}: I keep thinking \"{wrong_belief}\". Test me until it sticks.")
}

/// The JSON a hint is stored as; the web reads `prompt`.
pub fn hint_json(kind: &str, prompt: &str, now_secs: i64) -> String {
    serde_json::json!({ "kind": kind, "prompt": prompt, "at": now_secs }).to_string()
}

/// Search terms for related lessons: normalized words from the title and tags,
/// short stop-words dropped (from 2 chars for unspaced scripts, 4 otherwise).
pub fn overlap_query(title: &str, tags: &[String]) -> String {
    let mut terms: Vec<String> = Vec::new();
    for w in normalized_words(title)
        .into_iter()
        .chain(tags.iter().flat_map(|t| normalized_words(t)))
    {
        let min_len = if has_unspaced_script(&w) { 2 } else { 4 };
        if w.chars().count() >= min_len && !terms.iter().any(|t| t == &w) {
            terms.push(w);
        }
    }
    terms.truncate(6);
    terms.join(" ")
}

/// Calibration kept per learner: recent quiz scores and the levels they suggest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Calibration {
    #[serde(default)]
    pub scores: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_length: Option<String>,
}

const LEVELS: [&str; 4] = ["beginner", "intermediate", "advanced", "expert"];
const STRUGGLING_LENGTH: &str = "medium, one screen";

impl Calibration {
    /// Adds a quiz score and re-derives the suggestions. A field is suggested only while the
    /// learner left it at its default (`level_open`, `length_open`).
    pub fn record(&mut self, score: f64, level_open: bool, length_open: bool) {
        self.scores.push(score.clamp(0.0, 1.0));
        let excess = self.scores.len().saturating_sub(SCORE_WINDOW);
        self.scores.drain(..excess);
        self.level = None;
        self.answer_length = None;
        if self.scores.len() < MIN_SCORES {
            return;
        }
        let avg = self.scores.iter().sum::<f64>() / self.scores.len() as f64;
        if level_open && avg >= 0.85 {
            self.level = Some(LEVELS[1].to_string());
        }
        if length_open && avg < 0.5 {
            self.answer_length = Some(STRUGGLING_LENGTH.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Closer = (&'static str, fn(&mut Gates));

    fn open_gates() -> Gates {
        Gates {
            model_ready: true,
            now_secs: 10_000,
            last_turn_end_secs: Some(9_000),
            resources: Resources { memory_pressure: Some("normal".into()), swap_used_mb: Some(100), thermal: Some("nominal".into()), low_power: Some(false), total_ram_gb: 16.0 },
            ..Gates::default()
        }
    }

    #[test]
    fn model_tier_closes_on_each_gate() {
        assert_eq!(choose_tier(&open_gates()), Tier::Model);
        let closed: [Closer; 8] = [
            ("cold", |g| g.model_ready = false),
            ("turn", |g| g.generating = true),
            ("sight", |g| g.sight_analyzing = true),
            ("cooldown", |g| g.last_turn_end_secs = Some(g.now_secs - 5)),
            ("cap", |g| g.llm_calls_today = DAILY_LLM_CAP),
            ("pressure", |g| g.resources.memory_pressure = Some("warn".into())),
            ("swap", |g| g.resources.swap_used_mb = Some(COMPACT_SWAP_LIMIT_MB)),
            ("thermal", |g| g.resources.thermal = Some("serious".into())),
        ];
        for (name, mutate) in closed {
            let mut g = open_gates();
            mutate(&mut g);
            assert_eq!(choose_tier(&g), Tier::Template, "{name}");
        }
        let mut roomy = open_gates();
        roomy.resources.total_ram_gb = 64.0;
        roomy.resources.swap_used_mb = Some(4096);
        assert_eq!(choose_tier(&roomy), Tier::Model, "the swap limit is for compact Macs only");
        let mut saver = open_gates();
        saver.resources.low_power = Some(true);
        assert_eq!(choose_tier(&saver), Tier::Template);
    }

    #[test]
    fn quiz_outcome_follows_score_and_misses() {
        let missed = vec!["slope".to_string()];
        assert_eq!(quiz_outcome(0.5, &missed), Some(QuizOutcome::Rescue));
        assert_eq!(quiz_outcome(0.5, &[]), None);
        assert_eq!(quiz_outcome(0.8, &missed), None);
        assert_eq!(quiz_outcome(0.9, &[]), Some(QuizOutcome::Frontier));
    }

    #[test]
    fn templates_quote_the_lesson_and_replies_parse() {
        let text = "Velocity is the rate of change of position over time. Mass resists acceleration.";
        let cards = template_rescue_cards(&["velocity".to_string(), "entropy".to_string()], text);
        assert_eq!(cards.len(), 1);
        assert!(cards[0].back.starts_with("Velocity is the rate"));
        let reply = "```json\n{\"cards\":[{\"front\":\"a?\",\"back\":\"b\"},{\"front\":\"\",\"back\":\"x\"}]}\n```";
        assert_eq!(parse_cards(reply).len(), 1);
        assert!(parse_cards("no json").is_empty());
    }

    #[test]
    fn rescue_cards_quote_the_lessons_own_sentence_in_every_script() {
        let ja = "光合成は植物が光エネルギーを使って糖を作る反応です。この反応は葉緑体で行われます。";
        let cards = template_rescue_cards(&["葉緑体".to_string()], ja);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].back, "この反応は葉緑体で行われます。");

        let hi = "पौधे प्रकाश ऊर्जा को रासायनिक ऊर्जा में बदलते हैं। यह प्रक्रिया पत्तियों के हरित लवक में होती है।";
        let cards = template_rescue_cards(&["हरित लवक".to_string()], hi);
        assert_eq!(cards[0].back, "यह प्रक्रिया पत्तियों के हरित लवक में होती है।");

        let ar = "تحول النباتات الطاقة الضوئية إلى طاقة كيميائية. تحدث هذه العملية داخل البلاستيدات الخضراء؟ نعم.";
        let cards = template_rescue_cards(&["البلاستيدات".to_string()], ar);
        assert_eq!(cards[0].back, "تحدث هذه العملية داخل البلاستيدات الخضراء؟");
    }

    #[test]
    fn calibration_waits_for_evidence_and_skips_edited_fields() {
        let mut c = Calibration::default();
        for _ in 0..4 {
            c.record(1.0, true, true);
        }
        assert_eq!(c.level, None);
        c.record(1.0, true, true);
        assert_eq!(c.level.as_deref(), Some("intermediate"));
        c.record(1.0, false, true);
        assert_eq!(c.level, None, "an edited level is never suggested over");
        let mut weak = Calibration::default();
        for _ in 0..5 {
            weak.record(0.2, true, true);
        }
        assert_eq!(weak.answer_length.as_deref(), Some("medium, one screen"));
    }

    #[test]
    fn overlap_query_splits_cjk_punctuation_and_keeps_short_unspaced_terms() {
        assert_eq!(
            overlap_query("量子力学、波動入門", &["量子".into(), "の".into()]),
            "量子力学 波動入門 量子"
        );
        assert_eq!(
            overlap_query("Newton's Laws: Motion & Force", &["Physics".into(), "laws".into()]),
            "newtons laws motion force physics"
        );
    }
}
