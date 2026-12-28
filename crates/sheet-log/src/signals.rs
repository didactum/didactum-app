//! Distilled behavioral Tier-2 signal atoms (`<= 60 tok/turn`) from raw 60 Hz learner traces.
//!
//! Guarantees:
//! - Converts raw 60 Hz drag/pointer traces, dwell/jitter, reversals, boundary hits, lie taps,
//!   post-reveal exploration, game moves, voice self-repairs, and ink strokes into ultra-compact
//!   Tier-2 text atoms bounded to `<= 60` tokens per turn.
//! - **Symmetric non-pointer parity:** keyboard, voice, and switch-control modalities ALWAYS set
//!   `kinematics: None` and NEVER incur a confidence penalty for lacking pointer dwell/jitter.
//! - **Anti-creepy metadata:** every atom and turn block carries `internal_only: true` so prompt
//!   renderers distinguish private pedagogical guidance from text to quote aloud.

use serde::{Deserialize, Serialize};

/// Hard per-turn token budget for Tier-2 distilled behavioral signal atoms.
pub const MAX_TURN_TOKENS: usize = 60;

/// Modality through which a learner interaction occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputModality {
    Pointer,
    Touch,
    Keyboard,
    Voice,
    SwitchControl,
}

impl InputModality {
    /// Only continuous pointer/touch modalities carry meaningful dwell/jitter kinematics.
    /// Keyboard, voice, and switch-control MUST emit `kinematics: None`.
    pub fn has_pointer_kinematics(self) -> bool {
        matches!(self, Self::Pointer | Self::Touch)
    }
}

/// Coarse pointer micro-jitter bucket derived from 60 Hz drag traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JitterLevel {
    Low,
    Medium,
    High,
}

impl JitterLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "med",
            Self::High => "high",
        }
    }
}

/// Pointer/touch kinematics attached ONLY to pointer/touch traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kinematics {
    pub dwell_ms: u64,
    pub jitter: JitterLevel,
}

/// Neutral confidence weight from optional kinematics.
///
/// Enforces **symmetric non-pointer parity**: `None` (keyboard/voice/switch-control) ALWAYS
/// returns `1.0` — zero penalty for not having pointer dwell/jitter!
pub fn confidence_factor(kinematics: Option<&Kinematics>) -> f64 {
    match kinematics {
        None => 1.0,
        Some(k) => match k.jitter {
            JitterLevel::Low => 1.0,
            JitterLevel::Medium => 0.9,
            JitterLevel::High => 0.8,
        },
    }
}

/// A single 60 Hz sample point from a continuous drag or slider interaction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DragSample {
    pub t_ms: u64,
    pub value: f64,
}

/// Raw behavioral traces collected at up to 60 Hz before Tier-2 distillation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "trace", rename_all = "snake_case")]
pub enum RawTrace {
    Bet {
        id: String,
        value: f64,
        truth: f64,
        modality: InputModality,
        #[serde(default)]
        samples: Vec<DragSample>,
        #[serde(default)]
        dwell_ms: Option<u64>,
    },
    Slider {
        id: String,
        min_bound: f64,
        max_bound: f64,
        modality: InputModality,
        samples: Vec<DragSample>,
    },
    Lie {
        target: String,
        taps: Vec<String>,
        revealed: bool,
        modality: InputModality,
    },
    Explore {
        id: String,
        min_bound: f64,
        max_bound: f64,
        modality: InputModality,
        post_reveal_samples: Vec<DragSample>,
    },
    GameMove {
        id: String,
        moves: u32,
        #[serde(default)]
        optimal_moves: Option<u32>,
        modality: InputModality,
    },
    Voice {
        self_repair: bool,
        #[serde(default)]
        pause_count: u32,
    },
    Ink {
        id: String,
        stroke_count: u32,
        erase_count: u32,
        total_points: usize,
        modality: InputModality,
    },
}

/// Kind tag for a distilled Tier-2 signal atom (ordered by pedagogical priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    Bet,
    Lie,
    Explore,
    Slider,
    Voice,
    Game,
    Ink,
}

/// One distilled Tier-2 behavioral signal atom.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalAtom {
    pub kind: SignalKind,
    pub modality: InputModality,
    /// Strictly `None` for keyboard, voice, and switch-control modalities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinematics: Option<Kinematics>,
    /// Anti-creepy flag: ALWAYS `true`. Prompt renderers must never quote this aloud.
    pub internal_only: bool,
    /// Compact Tier-2 atom line, e.g. `prediction id=peak val=1.57 truth=0 gap=1.57 dwell=0.9s jitter=low`.
    pub compact: String,
}

impl SignalAtom {
    /// Distill one raw trace into an ultra-compact Tier-2 [`SignalAtom`].
    pub fn distill(trace: &RawTrace) -> Self {
        match trace {
            RawTrace::Bet { id, value, truth, modality, samples, dwell_ms } => {
                let id_tok = clean_id(id);
                let gap = (value - truth).abs();
                let kinematics = if modality.has_pointer_kinematics() {
                    let computed_dwell = dwell_ms.unwrap_or_else(|| estimate_dwell_ms(samples));
                    let jitter = classify_jitter(samples);
                    Some(Kinematics { dwell_ms: computed_dwell, jitter })
                } else {
                    None
                };
                let mut compact = format!(
                    "prediction id={id_tok} val={} truth={} gap={}",
                    fmt_num(*value),
                    fmt_num(*truth),
                    fmt_num(gap),
                );
                if let Some(k) = kinematics {
                    compact.push_str(&format!(
                        " dwell={}s jitter={}",
                        fmt_num(k.dwell_ms as f64 / 1000.0),
                        k.jitter.as_str()
                    ));
                }
                Self {
                    kind: SignalKind::Bet,
                    modality: *modality,
                    kinematics,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::Slider { id, min_bound, max_bound, modality, samples } => {
                let id_tok = clean_id(id);
                let stats = analyze_drag_series(samples, *min_bound, *max_bound);
                let kinematics = if modality.has_pointer_kinematics() && !samples.is_empty() {
                    Some(Kinematics {
                        dwell_ms: estimate_dwell_ms(samples),
                        jitter: classify_jitter(samples),
                    })
                } else {
                    None
                };
                let compact = format!(
                    "slider id={id_tok} range={}..{} reversals={} edge_hit={} moves={}",
                    fmt_num(stats.min_seen),
                    fmt_num(stats.max_seen),
                    stats.reversals,
                    stats.edge_hits,
                    stats.moves,
                );
                Self {
                    kind: SignalKind::Slider,
                    modality: *modality,
                    kinematics,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::Lie { target, taps, revealed, modality } => {
                let target_tok = clean_id(target);
                let misses = taps.iter().filter(|t| t.as_str() != target.as_str()).count();
                let taps_list = taps
                    .iter()
                    .take(6)
                    .map(|t| clean_id(t))
                    .collect::<Vec<_>>()
                    .join(",");
                let compact = format!(
                    "lie target={target_tok} misses={misses} taps=[{taps_list}] revealed={revealed}"
                );
                Self {
                    kind: SignalKind::Lie,
                    modality: *modality,
                    kinematics: None,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::Explore { id, min_bound, max_bound, modality, post_reveal_samples } => {
                let id_tok = clean_id(id);
                let stats = analyze_drag_series(post_reveal_samples, *min_bound, *max_bound);
                let span = (max_bound - min_bound).abs().max(1e-9);
                let tol = span * 0.12;
                let touched_low = stats.has_samples && (stats.min_seen - *min_bound).abs() <= tol;
                let touched_high = stats.has_samples && (*max_bound - stats.max_seen).abs() <= tol;
                let extremes = touched_low && touched_high;
                let kinematics =
                    if modality.has_pointer_kinematics() && !post_reveal_samples.is_empty() {
                        Some(Kinematics {
                            dwell_ms: estimate_dwell_ms(post_reveal_samples),
                            jitter: classify_jitter(post_reveal_samples),
                        })
                    } else {
                        None
                    };
                let compact = format!(
                    "explore id={id_tok} post_reveal_moves={} extremes={extremes}",
                    stats.moves
                );
                Self {
                    kind: SignalKind::Explore,
                    modality: *modality,
                    kinematics,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::GameMove { id, moves, optimal_moves, modality } => {
                let id_tok = clean_id(id);
                let mut compact = format!("game id={id_tok} moves={moves}");
                if let Some(opt) = optimal_moves {
                    compact.push_str(&format!(" opt={opt}"));
                }
                Self {
                    kind: SignalKind::Game,
                    modality: *modality,
                    kinematics: None,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::Voice { self_repair, pause_count } => {
                let mut compact = format!("voice self_repair={self_repair}");
                if *pause_count > 0 {
                    compact.push_str(&format!(" pauses={pause_count}"));
                }
                Self {
                    kind: SignalKind::Voice,
                    modality: InputModality::Voice,
                    kinematics: None,
                    internal_only: true,
                    compact,
                }
            }
            RawTrace::Ink { id, stroke_count, erase_count, total_points, modality } => {
                let id_tok = clean_id(id);
                let compact = format!(
                    "ink id={id_tok} strokes={stroke_count} erases={erase_count} pts={total_points}"
                );
                Self {
                    kind: SignalKind::Ink,
                    modality: *modality,
                    kinematics: None,
                    internal_only: true,
                    compact,
                }
            }
        }
    }
}

/// Anti-creepy turn-level container holding budgeted Tier-2 signal atoms (`<= 60 tok/turn`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSignalBlock {
    /// Always `true`: marks these behavioral signals as private tutor guidance.
    pub internal_only: bool,
    /// Explicit anti-creepy guard reminding prompt builders never to recite dwell/jitter aloud.
    pub do_not_quote_aloud: bool,
    pub atoms: Vec<String>,
    pub estimated_tokens: usize,
    pub dropped_count: usize,
}

impl PromptSignalBlock {
    /// Distill a batch of raw traces into a turn-level block capped at `max_tokens`
    /// (clamped to [`MAX_TURN_TOKENS`]).
    pub fn from_traces(traces: &[RawTrace], max_tokens: usize) -> Self {
        let atoms: Vec<SignalAtom> = traces.iter().map(SignalAtom::distill).collect();
        Self::from_atoms(&atoms, max_tokens)
    }

    /// Pack pre-distilled atoms into a budgeted turn block (`<= min(max_tokens, 60)` tokens),
    /// prioritizing highest-value diagnostic signals (`Bet`, `Lie`, `Explore`, `Slider`, `Voice`,
    /// `Game`, `Ink`).
    pub fn from_atoms(atoms: &[SignalAtom], max_tokens: usize) -> Self {
        let budget = max_tokens.min(MAX_TURN_TOKENS);
        let mut ordered: Vec<(usize, &SignalAtom)> = atoms.iter().enumerate().collect();
        ordered.sort_by_key(|(idx, atom)| (atom.kind, *idx));

        let mut kept = Vec::new();
        let mut used_tokens = 0usize;
        let mut dropped_count = 0usize;

        for (_, atom) in ordered {
            let cost = estimate_tokens(&atom.compact);
            if used_tokens + cost <= budget {
                kept.push(atom.compact.clone());
                used_tokens += cost;
            } else {
                dropped_count += 1;
            }
        }

        Self {
            internal_only: true,
            do_not_quote_aloud: true,
            atoms: kept,
            estimated_tokens: used_tokens,
            dropped_count,
        }
    }

    /// Render the internal-only atom lines joined by `\n`.
    /// Callers embedding this in a prompt should inspect `self.internal_only` and wrap in a
    /// non-quotable system/private-telemetry section.
    pub fn render_lines(&self) -> String {
        self.atoms.join("\n")
    }
}

/// Conservative BPE-like token estimator so budgeted output stays safely under 60 real tokens.
pub fn estimate_tokens(text: &str) -> usize {
    if text.trim().is_empty() {
        return 0;
    }
    let word_pieces = text
        .split(|c: char| c.is_whitespace() || matches!(c, '=' | ',' | '[' | ']'))
        .filter(|s| !s.is_empty())
        .count();
    let char_based = text.len().div_ceil(4);
    word_pieces.max(char_based)
}

struct DragSeriesStats {
    has_samples: bool,
    min_seen: f64,
    max_seen: f64,
    reversals: u32,
    edge_hits: u32,
    moves: u32,
}

fn analyze_drag_series(samples: &[DragSample], min_bound: f64, max_bound: f64) -> DragSeriesStats {
    let finite: Vec<DragSample> = samples.iter().copied().filter(|s| s.value.is_finite()).collect();
    if finite.is_empty() {
        return DragSeriesStats {
            has_samples: false,
            min_seen: min_bound,
            max_seen: max_bound,
            reversals: 0,
            edge_hits: 0,
            moves: 0,
        };
    }

    let span = (max_bound - min_bound).abs().max(1e-6);
    let move_eps = (span * 0.015).max(1e-4);
    let edge_eps = (span * 0.01).max(1e-4);

    let mut min_seen = finite[0].value;
    let mut max_seen = finite[0].value;
    let mut reversals = 0u32;
    let mut edge_hits = 0u32;
    let mut moves = 0u32;

    let mut last_dir: i8 = 0;
    let mut anchor = finite[0].value;
    let mut at_edge = (finite[0].value - min_bound).abs() <= edge_eps
        || (max_bound - finite[0].value).abs() <= edge_eps;
    if at_edge {
        edge_hits += 1;
    }

    for s in finite.iter().skip(1) {
        min_seen = min_seen.min(s.value);
        max_seen = max_seen.max(s.value);

        let now_edge = (s.value - min_bound).abs() <= edge_eps
            || (max_bound - s.value).abs() <= edge_eps;
        if now_edge && !at_edge {
            edge_hits += 1;
        }
        at_edge = now_edge;

        let delta = s.value - anchor;
        if delta.abs() >= move_eps {
            moves += 1;
            let dir = if delta > 0.0 { 1 } else { -1 };
            if last_dir != 0 && dir != last_dir {
                reversals += 1;
            }
            last_dir = dir;
            anchor = s.value;
        }
    }

    DragSeriesStats {
        has_samples: true,
        min_seen,
        max_seen,
        reversals,
        edge_hits,
        moves,
    }
}

fn estimate_dwell_ms(samples: &[DragSample]) -> u64 {
    if samples.len() < 2 {
        return 0;
    }
    let last = samples[samples.len() - 1];
    let mut dwell_start = last.t_ms;
    let eps = 0.01;
    for s in samples.iter().rev().skip(1) {
        if (s.value - last.value).abs() <= eps {
            dwell_start = s.t_ms;
        } else {
            break;
        }
    }
    last.t_ms.saturating_sub(dwell_start)
}

fn classify_jitter(samples: &[DragSample]) -> JitterLevel {
    if samples.len() < 4 {
        return JitterLevel::Low;
    }
    let mut sign_flips = 0usize;
    let mut active_steps = 0usize;
    let mut prev_dir = 0i8;
    for w in samples.windows(2) {
        let d = w[1].value - w[0].value;
        if d.abs() < 1e-4 {
            continue;
        }
        active_steps += 1;
        let dir = if d > 0.0 { 1 } else { -1 };
        if prev_dir != 0 && dir != prev_dir {
            sign_flips += 1;
        }
        prev_dir = dir;
    }
    if active_steps < 3 {
        return JitterLevel::Low;
    }
    let flip_ratio = sign_flips as f64 / active_steps as f64;
    if flip_ratio >= 0.45 {
        JitterLevel::High
    } else if flip_ratio >= 0.2 {
        JitterLevel::Medium
    } else {
        JitterLevel::Low
    }
}

fn clean_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(24)
        .collect();
    if cleaned.is_empty() {
        "x".to_string()
    } else {
        cleaned
    }
}

fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let rounded = (v * 100.0).round() / 100.0;
    let normalized = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = format!("{normalized:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distills_all_tier2_atom_shapes_cleanly() {
        // 60 Hz smooth drag then 0.9s dwell at 1.57
        let mut bet_samples = Vec::new();
        for i in 0..30 {
            bet_samples.push(DragSample { t_ms: i * 16, value: (i as f64 / 29.0) * 1.57 });
        }
        bet_samples.push(DragSample { t_ms: 29 * 16 + 900, value: 1.57 });

        let bet = SignalAtom::distill(&RawTrace::Bet {
            id: "peak".into(),
            value: 1.57,
            truth: 0.0,
            modality: InputModality::Pointer,
            samples: bet_samples,
            dwell_ms: None,
        });
        assert!(bet.internal_only);
        assert_eq!(
            bet.compact,
            "prediction id=peak val=1.57 truth=0 gap=1.57 dwell=0.9s jitter=low"
        );

        // Slider with 4 reversals, range 0.1..4.9, 0 edge hits (bounds 0..5)
        let slider_vals = [2.5, 4.9, 0.1, 4.0, 0.5, 3.0];
        let mut slider_samples = Vec::new();
        let mut t = 0u64;
        for pair in slider_vals.windows(2) {
            for step in 0..4 {
                let frac = step as f64 / 3.0;
                slider_samples.push(DragSample {
                    t_ms: t,
                    value: pair[0] + (pair[1] - pair[0]) * frac,
                });
                t += 16;
            }
        }
        let slider = SignalAtom::distill(&RawTrace::Slider {
            id: "k".into(),
            min_bound: 0.0,
            max_bound: 5.0,
            modality: InputModality::Pointer,
            samples: slider_samples,
        });
        assert!(slider.internal_only);
        assert!(slider.compact.starts_with("slider id=k range=0.1..4.9 reversals=4 edge_hit=0 moves="));

        let lie = SignalAtom::distill(&RawTrace::Lie {
            target: "s4".into(),
            taps: vec!["s2".into(), "s3".into(), "s4".into()],
            revealed: true,
            modality: InputModality::Pointer,
        });
        assert_eq!(lie.compact, "lie target=s4 misses=2 taps=[s2,s3,s4] revealed=true");

        let explore = SignalAtom::distill(&RawTrace::Explore {
            id: "wave".into(),
            min_bound: 0.0,
            max_bound: 10.0,
            modality: InputModality::Touch,
            post_reveal_samples: (0..10)
                .map(|i| DragSample { t_ms: i * 16, value: (i as f64) * 1.1 })
                .collect(),
        });
        assert_eq!(explore.compact, "explore id=wave post_reveal_moves=9 extremes=true");

        let voice = SignalAtom::distill(&RawTrace::Voice { self_repair: true, pause_count: 0 });
        assert_eq!(voice.compact, "voice self_repair=true");
        assert_eq!(voice.kinematics, None);
    }

    #[test]
    fn enforces_symmetric_non_pointer_parity_without_confidence_penalty() {
        let noisy_samples: Vec<DragSample> = (0..20)
            .map(|i| DragSample { t_ms: i * 16, value: if i % 2 == 0 { 1.0 } else { 2.0 } })
            .collect();

        for modality in [
            InputModality::Keyboard,
            InputModality::Voice,
            InputModality::SwitchControl,
        ] {
            let atom = SignalAtom::distill(&RawTrace::Bet {
                id: "peak".into(),
                value: 1.57,
                truth: 0.0,
                modality,
                samples: noisy_samples.clone(),
                dwell_ms: Some(1200),
            });
            assert_eq!(atom.kinematics, None, "non-pointer {modality:?} must omit kinematics");
            assert!(!atom.compact.contains("dwell="));
            assert!(!atom.compact.contains("jitter="));
            assert_eq!(confidence_factor(atom.kinematics.as_ref()), 1.0);
        }
    }

    #[test]
    fn turn_block_enforces_60_token_budget_and_internal_only_anti_creepy_flags() {
        let traces: Vec<RawTrace> = (0..12)
            .map(|i| RawTrace::Slider {
                id: format!("param_{i}"),
                min_bound: 0.0,
                max_bound: 10.0,
                modality: InputModality::Pointer,
                samples: vec![
                    DragSample { t_ms: 0, value: 1.0 },
                    DragSample { t_ms: 16, value: 8.0 },
                    DragSample { t_ms: 32, value: 2.0 },
                ],
            })
            .collect();

        let block = PromptSignalBlock::from_traces(&traces, 100);
        assert!(block.internal_only);
        assert!(block.do_not_quote_aloud);
        assert!(
            block.estimated_tokens <= MAX_TURN_TOKENS,
            "exceeded 60 tok budget: {}",
            block.estimated_tokens
        );
        assert!(block.dropped_count > 0);
        assert!(!block.atoms.is_empty());
    }
}
