//! Deterministic compact `[STAGE]` interaction summary formatter for feeding learner moves
//! (prediction choice, lie spotted/missed, slider trace, generic action) back into `log_mastery`.
use serde::{Deserialize, Serialize};

const MAX_FIELD_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StageInteraction {
    Bet {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        truth: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<f64>,
    },
    LieHunt {
        target: String,
        spotted: bool,
        #[serde(default)]
        misses: u32,
        #[serde(default)]
        revealed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    SliderTrace {
        id: String,
        param: String,
        start: f64,
        end: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_seen: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_seen: Option<f64>,
        #[serde(default)]
        moves: u32,
    },
    Action {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default)]
        moves: u32,
    },
}

fn sanitize(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= MAX_FIELD_CHARS {
        trimmed
    } else {
        let mut s: String = trimmed.chars().take(MAX_FIELD_CHARS.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn token(raw: &str) -> String {
    let s = sanitize(raw);
    if s.contains([' ', '"']) {
        format!("\"{}\"", s.replace('"', "'"))
    } else {
        s
    }
}

fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "nan".into();
    }
    let rounded = (v * 1000.0).round() / 1000.0;
    let normalized = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = format!("{normalized:.3}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

/// Format a single learner interaction event as a compact `[STAGE] ...` context line.
/// Pre-reveal lie-hunt rationales (`why`) are omitted unless `spotted || revealed`.
pub fn format_stage_interaction(stage_id: &str, event: &StageInteraction) -> String {
    let sid = token(stage_id);
    match event {
        StageInteraction::Bet { id, choice, value, truth, gap } => {
            let mut out = format!("[STAGE] {sid} prediction id={}", token(id));
            if let Some(c) = choice {
                out.push_str(&format!(" choice={}", token(c)));
            }
            if let Some(v) = value {
                out.push_str(&format!(" value={}", fmt_num(*v)));
            }
            if let Some(t) = truth {
                out.push_str(&format!(" truth={}", token(t)));
            }
            if let Some(g) = gap {
                out.push_str(&format!(" gap={}", fmt_num(*g)));
            }
            out
        }
        StageInteraction::LieHunt { target, spotted, misses, revealed, why } => {
            let outcome = if *spotted { "spotted" } else { "missed" };
            let mut out = format!(
                "[STAGE] {sid} lie target={} outcome={outcome} misses={misses}",
                token(target)
            );
            if (*spotted || *revealed) && why.as_deref().is_some_and(|w| !w.trim().is_empty()) {
                out.push_str(&format!(" why={}", token(why.as_deref().unwrap_or(""))));
            }
            out
        }
        StageInteraction::SliderTrace { id, param, start, end, min_seen, max_seen, moves } => {
            let lo = min_seen.unwrap_or(start.min(*end));
            let hi = max_seen.unwrap_or(start.max(*end));
            format!(
                "[STAGE] {sid} slider id={} param={} start={} end={} range={}..{} moves={moves}",
                token(id),
                token(param),
                fmt_num(*start),
                fmt_num(*end),
                fmt_num(lo),
                fmt_num(hi),
            )
        }
        StageInteraction::Action { id, value, moves } => {
            let mut out = format!("[STAGE] {sid} action id={}", token(id));
            if let Some(v) = value {
                out.push_str(&format!(" value={}", token(v)));
            }
            out.push_str(&format!(" moves={moves}"));
            out
        }
    }
}

/// Format multiple learner interactions as newline-joined `[STAGE]` context lines.
pub fn format_stage_interactions(stage_id: &str, events: &[StageInteraction]) -> String {
    events
        .iter()
        .map(|ev| format_stage_interaction(stage_id, ev))
        .collect::<Vec<_>>()
        .join("\n")
}
