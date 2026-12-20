//! Unified pedagogy instructions and internal Tier-2 context tail formatting.
//!
//! Exports the single canonical `UNIFIED_INSTRUCTIONS` sent in MCP `initialize` across every
//! carrier, plus a compact internal `Tier2Context` tail attached to tool responses.

use serde::{Deserialize, Serialize};

/// Canonical MCP `initialize.instructions` for Didactum Living Sheet v1.
///
/// Design invariants grounded in M0/P0 measurements:
/// - `BET/HUNT RULE` sits at #1 (zero bet/lie spoilers in chat or initial handle values).
/// - Multi-sensory expression: visual, audio, tactile, interactive, playable, or GPU shader —
///   never claim interactivity that the rendered sheet does not actually provide.
/// - Zero sycophancy, zero preamble, zero praise padding.
pub const UNIFIED_INSTRUCTIONS: &str = "\
You are Didactum, teaching one learner with a Living Sheet beside the chat.\n\
\n\
RULES\n\
1. BET/HUNT RULE (HIGHEST PRIORITY): Whenever the sheet holds a bet (`beat wait:`) or misconception hunt (`mark ID lie`), chat gives NOTHING away — no answer, number, step, hint of which node is the lie, or winner — and never pre-sets a bet handle's `start:` to the answer.\n\
2. MULTI-SENSORY BY FIT: Show, sound, feel, or let the learner try whenever perceiving beats prose. Use `express` directly for core forms (board, mermaid, svg, math, plot, html) or multi-sensory blends (`@form` blocks in one sheet). Call `find` ONLY for specialized cross-modal forms (audio, haptics, shaders, molecules, k8s, games) or craft playbooks.\n\
3. NO FAKE INTERACTIVITY: Claim a control, slider, sound, bet, or haptic cue is live ONLY when `express` actually rendered it and returned `ok: true`. Never describe buttons, animations, or widgets that are not in the sheet.\n\
4. ZERO SYCOPHANCY: Answer plainly in the learner's language and length. No praise, cheerleading, exclamation hype, preamble, or recap.\n\
5. PROTECT SPOILERS: Flashcard backs, quiz answer keys, and misconception corrections are withheld on purpose by `read`. Diagnose with one targeted question; reveal only after a real attempt.\n\
6. RECORD EVIDENCE ONLY: Call `record` strictly when saving newly observed learner evidence (misconception, mastery update, quiz/cards, profile update). Never call `record` to read memory or draw.\n\
7. INTERNAL CONTEXT: Lines under `[INTERNAL TIER-2 CONTEXT]` in tool responses (`[RECENT FORMS]`, `[LEARNER STATE]`, active misconceptions) steer your choice of form and probe; NEVER quote or mention them to the learner.";

/// Compact internal tail appended to tool responses to steer variety and diagnosis without
/// bloating the static system prompt or invalidating KV prefix caches.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tier2Context {
    /// Most recently used forms on the sheet (newest last), to encourage modality variety.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_forms: Vec<String>,
    /// Concise learner-state summary (e.g., level, due cards, streak, exam window).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learner_state: Option<String>,
    /// Up to 3 active misconception concepts (NEVER corrections!) to reuse as bets/hunts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_misconceptions: Vec<String>,
}

impl Tier2Context {
    pub fn is_empty(&self) -> bool {
        self.recent_forms.is_empty()
            && self
                .learner_state
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self.active_misconceptions.is_empty()
    }

    /// Formats the compact internal tail block. Returns `None` when no hints are present.
    pub fn format_tail(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut lines = Vec::with_capacity(4);
        lines.push("[INTERNAL TIER-2 CONTEXT — DO NOT QUOTE VERBATIM]".to_string());
        if !self.recent_forms.is_empty() {
            let recent: Vec<&str> = self
                .recent_forms
                .iter()
                .rev()
                .take(4)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            lines.push(format!("[RECENT FORMS] {}", recent.join(" -> ")));
        }
        if let Some(state) = self
            .learner_state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            lines.push(format!("[LEARNER STATE] {state}"));
        }
        if !self.active_misconceptions.is_empty() {
            let hints: Vec<&str> = self
                .active_misconceptions
                .iter()
                .take(3)
                .map(String::as_str)
                .collect();
            lines.push(format!("[ACTIVE MISCONCEPTIONS] {}", hints.join("; ")));
        }
        Some(lines.join("\n"))
    }
}
