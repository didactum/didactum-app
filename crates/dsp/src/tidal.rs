//! Clean-room pure-Rust Tidal mini-notation parser and cycle evaluator.
//!
//! Zero external/copyleft code: implements a recursive-descent parser and exact
//! rational/cycle-span query engine supporting:
//! - Pitch atoms: note names with sharps (`c#4`) and flats (`bb3`), naturals (`a4`),
//!   explicit frequencies (`440hz`, `220.5`), optional inline voice prefix (`pluck:c4`),
//!   and rests (`~`).
//! - `[ ... ]` grouping / subdivision
//! - `< ... >` alternation across cycles
//! - `,` polyphony / stacking
//! - `*n` speed up (integer or fractional)
//! - `/n` slow down across cycles (integer or fractional)
//! - `@w` weight / elongation within a sequence
//! - `!n` replication within a sequence
//! - `?` / `?p` deterministic seeded degradation
//! - `(k,n)` / `(k,n,r)` Euclidean rhythms via Bjorklund's algorithm

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::synth::VoiceKind;

/// Parse or compilation error for Tidal mini-notation.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum TidalError {
    #[error("empty pattern")]
    EmptyPattern,
    #[error("unexpected end of input: expected {expected}")]
    UnexpectedEof { expected: &'static str },
    #[error("unexpected character '{ch}' at byte offset {pos}")]
    UnexpectedChar { ch: char, pos: usize },
    #[error("invalid token '{token}' at byte offset {pos}")]
    InvalidToken { token: String, pos: usize },
    #[error("invalid numeric parameter '{raw}' at byte offset {pos}")]
    InvalidNumber { raw: String, pos: usize },
    #[error("invalid Euclidean rhythm ({k}, {n}) at byte offset {pos}: steps must be > 0")]
    InvalidEuclidean { k: usize, n: usize, pos: usize },
    #[error("invalid cycle_ms {0}: must be finite and > 0")]
    InvalidCycleMs(f64),
    #[error("unmatched closing delimiter '{ch}' at byte offset {pos}")]
    UnmatchedDelimiter { ch: char, pos: usize },
}

/// A compiled, time-ordered musical/acoustic event ready for synthesis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledEvent {
    /// Onset time in milliseconds from the beginning of cycle 0.
    pub at_ms: f64,
    /// Event duration in milliseconds.
    pub dur_ms: f64,
    /// Fundamental frequency in Hz.
    pub hz: f64,
    /// Normalized velocity in `[0.0, 1.0]`.
    pub velocity: f32,
    /// Synthesis voice for this event.
    pub voice: VoiceKind,
    /// Zero-based cycle index in which this event begins.
    pub cycle: u32,
}

impl ScheduledEvent {
    /// Construct an upward continuous pitch glide (`sound rise`, default 220 Hz -> 660 Hz).
    pub fn sound_rise(at_ms: f64, dur_ms: f64, velocity: f32) -> Self {
        Self {
            at_ms,
            dur_ms,
            hz: 220.0,
            velocity: velocity.clamp(0.0, 1.0),
            voice: VoiceKind::Glide { end_hz: 660.0 },
            cycle: 0,
        }
    }

    /// Construct a downward continuous pitch glide (`sound fall`, default 660 Hz -> 220 Hz).
    pub fn sound_fall(at_ms: f64, dur_ms: f64, velocity: f32) -> Self {
        Self {
            at_ms,
            dur_ms,
            hz: 660.0,
            velocity: velocity.clamp(0.0, 1.0),
            voice: VoiceKind::Glide { end_hz: 220.0 },
            cycle: 0,
        }
    }
}

/// Abstract syntax tree for parsed Tidal mini-notation.
#[derive(Debug, Clone, PartialEq)]
pub enum TidalExpr {
    /// Silent rest (`~`).
    Rest,
    /// Pitched atom with optional explicit voice override.
    Note {
        hz: f64,
        voice: Option<VoiceKind>,
    },
    /// Sequential subdivision where each item carries a relative weight.
    Seq(Vec<WeightedExpr>),
    /// Concurrent polyphonic layers (`,` operator).
    Stack(Vec<TidalExpr>),
    /// Cycle-by-cycle alternation (`< ... >`).
    Alt(Vec<TidalExpr>),
    /// Speed up (`*n`).
    Fast(Box<TidalExpr>, f64),
    /// Slow down (`/n`).
    Slow(Box<TidalExpr>, f64),
    /// Seeded probabilistic degradation (`?` or `?p`).
    Degrade {
        inner: Box<TidalExpr>,
        prob: f64,
        node_id: u64,
    },
    /// Euclidean rhythm `(k, n, r)` via Bjorklund's algorithm.
    Euclidean {
        inner: Box<TidalExpr>,
        pulses: usize,
        steps: usize,
        rotation: isize,
    },
    /// Sequence-level replication (`!n`), expanded by enclosing `Seq`.
    Replicate(Box<TidalExpr>, usize),
    /// Relative duration weight (`@w`), consumed by enclosing `Seq`.
    Weight(Box<TidalExpr>, f64),
}

/// An expression paired with its relative duration weight inside a `Seq`.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedExpr {
    pub expr: TidalExpr,
    pub weight: f64,
}

/// Convert a musical note name (e.g., `"c4"`, `"c#4"`, `"bb3"`, `"A4"`, `"f#2"`, `"eb"`)
/// or explicit Hz literal (`"440hz"`, `"220.5hz"`, `"440"`) to frequency in Hz.
///
/// Uses equal temperament with `A4 = 440.0 Hz` (`MIDI 69`, `C4 = MIDI 60`).
/// If octave is omitted on a note name (e.g., `"c"`, `"bb"`), defaults to octave 4.
pub fn note_to_hz(token: &str) -> Option<f64> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Explicit Hz suffix (e.g. "440hz", "220.5hz")
    if let Some(num_part) = lower.strip_suffix("hz") {
        let hz: f64 = num_part.parse().ok()?;
        return (hz.is_finite() && hz > 0.0).then_some(hz);
    }

    // Bare numeric Hz literal (e.g. "440", "261.63")
    if lower
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_digit())
    {
        let hz: f64 = lower.parse().ok()?;
        return (hz.is_finite() && hz > 0.0).then_some(hz);
    }

    let bytes = lower.as_bytes();
    let base_semitone: i32 = match bytes[0] {
        b'c' => 0,
        b'd' => 2,
        b'e' => 4,
        b'f' => 5,
        b'g' => 7,
        b'a' => 9,
        b'b' => 11,
        _ => return None,
    };

    let mut idx = 1;
    let mut accidental: i32 = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'#' => {
                accidental += 1;
                idx += 1;
            }
            b'b' => {
                accidental -= 1;
                idx += 1;
            }
            _ => break,
        }
    }

    // Cap accidentals to reasonable double-sharp/double-flat range
    if accidental.abs() > 2 {
        return None;
    }

    let octave: i32 = if idx == bytes.len() {
        4
    } else {
        let oct_str = &lower[idx..];
        let oct: i32 = oct_str.parse().ok()?;
        if !(-1..=10).contains(&oct) {
            return None;
        }
        oct
    };

    let midi = (octave + 1) * 12 + base_semitone + accidental;
    let hz = 440.0 * 2.0_f64.powf((midi - 69) as f64 / 12.0);
    (hz.is_finite() && hz > 0.0).then_some(hz)
}

/// Compute a Euclidean rhythm of `pulses` (`k`) evenly distributed across `steps` (`n`),
/// rotated left by `rotation` (`r`, supporting negative values).
///
/// Implements Bjorklund's algorithm cleanly in pure Rust.
/// Returns an empty `Vec` if `steps == 0`.
pub fn bjorklund(pulses: usize, steps: usize, rotation: isize) -> Vec<bool> {
    if steps == 0 {
        return Vec::new();
    }
    if pulses == 0 {
        return vec![false; steps];
    }
    if pulses >= steps {
        return vec![true; steps];
    }

    let mut groups: Vec<Vec<bool>> = (0..pulses).map(|_| vec![true]).collect();
    let mut remainder: Vec<Vec<bool>> = (0..(steps - pulses)).map(|_| vec![false]).collect();

    while remainder.len() > 1 {
        let pair_count = groups.len().min(remainder.len());
        let mut next_groups = Vec::with_capacity(pair_count);
        for i in 0..pair_count {
            let mut combined = groups[i].clone();
            combined.extend_from_slice(&remainder[i]);
            next_groups.push(combined);
        }
        let next_remainder = if groups.len() > pair_count {
            groups.split_off(pair_count)
        } else {
            remainder.split_off(pair_count)
        };
        groups = next_groups;
        remainder = next_remainder;
    }

    let mut pattern = Vec::with_capacity(steps);
    for g in groups {
        pattern.extend(g);
    }
    for r in remainder {
        pattern.extend(r);
    }

    let shift = rotation.rem_euclid(steps as isize) as usize;
    pattern.rotate_left(shift);
    pattern
}

/// Parse a Tidal mini-notation string into an AST (`TidalExpr`).
pub fn parse_tidal(input: &str) -> Result<TidalExpr, TidalError> {
    let mut parser = Parser::new(input);
    parser.skip_ws();
    if parser.is_eof() {
        return Err(TidalError::EmptyPattern);
    }
    let expr = parser.parse_stack(None)?;
    parser.skip_ws();
    if let Some((pos, ch)) = parser.peek_char() {
        return Err(TidalError::UnmatchedDelimiter { ch, pos });
    }
    Ok(expr)
}

/// Compile a Tidal mini-notation pattern into sorted `ScheduledEvent`s using `VoiceKind::Sine`.
///
/// - `cycles`: number of cycles to render (`0` returns an empty `Vec`).
/// - `cycle_ms`: duration of one cycle in milliseconds (must be finite and `> 0.0`).
/// - `seed`: deterministic PRNG seed used for `?` degradation.
pub fn compile_tidal(
    pattern: &str,
    cycles: u32,
    cycle_ms: f64,
    seed: u64,
) -> Result<Vec<ScheduledEvent>, TidalError> {
    compile_tidal_with_voice(pattern, cycles, cycle_ms, VoiceKind::Sine, seed)
}

/// Compile a Tidal mini-notation pattern into sorted `ScheduledEvent`s with a specified default voice.
pub fn compile_tidal_with_voice(
    pattern: &str,
    cycles: u32,
    cycle_ms: f64,
    default_voice: VoiceKind,
    seed: u64,
) -> Result<Vec<ScheduledEvent>, TidalError> {
    if !cycle_ms.is_finite() || cycle_ms <= 0.0 {
        return Err(TidalError::InvalidCycleMs(cycle_ms));
    }
    let expr = parse_tidal(pattern)?;
    if cycles == 0 {
        return Ok(Vec::new());
    }
    Ok(evaluate_expr(&expr, cycles, cycle_ms, default_voice, seed))
}

/// Evaluate a pre-parsed `TidalExpr` across `cycles` cycles.
pub fn evaluate_expr(
    expr: &TidalExpr,
    cycles: u32,
    cycle_ms: f64,
    default_voice: VoiceKind,
    seed: u64,
) -> Vec<ScheduledEvent> {
    if cycles == 0 || !cycle_ms.is_finite() || cycle_ms <= 0.0 {
        return Vec::new();
    }

    let ctx = EvalCtx {
        default_voice,
        seed,
    };
    let span = Span {
        start: 0.0,
        end: cycles as f64,
    };
    let raw_events = query_expr(expr, span, &ctx);

    let eps = 1e-9;
    let mut events = Vec::with_capacity(raw_events.len());
    for ev in raw_events {
        // Trigger only when this query contains the true onset of the event (`part.start == whole.start`)
        // and the onset lies inside `[0, cycles)`.
        if (ev.part.start - ev.whole.start).abs() > eps {
            continue;
        }
        if ev.whole.start < -eps || ev.whole.start >= cycles as f64 - eps {
            continue;
        }
        let start_cyc = ev.whole.start.max(0.0);
        let end_cyc = ev.whole.end.max(start_cyc);
        let dur_cyc = end_cyc - start_cyc;
        if dur_cyc <= eps {
            continue;
        }
        let at_ms = start_cyc * cycle_ms;
        let dur_ms = dur_cyc * cycle_ms;
        let cycle = (start_cyc + eps).floor().max(0.0) as u32;
        events.push(ScheduledEvent {
            at_ms,
            dur_ms,
            hz: ev.hz,
            velocity: 0.8,
            voice: ev.voice,
            cycle,
        });
    }

    events.sort_by(|a, b| {
        a.at_ms
            .total_cmp(&b.at_ms)
            .then_with(|| a.cycle.cmp(&b.cycle))
            .then_with(|| a.hz.total_cmp(&b.hz))
            .then_with(|| a.dur_ms.total_cmp(&b.dur_ms))
    });
    events
}

// ---------------------------------------------------------------------------
// Recursive-descent parser
// ---------------------------------------------------------------------------

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    next_degrade_id: u64,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            next_degrade_id: 1,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn peek_char(&self) -> Option<(usize, char)> {
        self.src[self.pos..].chars().next().map(|c| (self.pos, c))
    }

    fn bump_char(&mut self) -> Option<(usize, char)> {
        let (pos, ch) = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some((pos, ch))
    }

    fn skip_ws(&mut self) {
        while let Some((_, ch)) = self.peek_char() {
            if ch.is_whitespace() {
                self.bump_char();
            } else {
                break;
            }
        }
    }

    /// Parse comma-separated polyphonic layers until `closing` delimiter or EOF.
    fn parse_stack(&mut self, closing: Option<char>) -> Result<TidalExpr, TidalError> {
        let mut layers = Vec::new();
        loop {
            self.skip_ws();
            let seq = self.parse_seq(closing, true)?;
            layers.push(seq);
            self.skip_ws();
            match self.peek_char() {
                Some((_, ',')) => {
                    self.bump_char();
                }
                _ => break,
            }
        }
        if layers.len() == 1 {
            Ok(layers.pop().expect("single layer"))
        } else {
            Ok(TidalExpr::Stack(layers))
        }
    }

    /// Parse a whitespace-separated sequence of items until `,` (if `stop_on_comma`),
    /// `closing` delimiter, or EOF.
    fn parse_seq(
        &mut self,
        closing: Option<char>,
        stop_on_comma: bool,
    ) -> Result<TidalExpr, TidalError> {
        let mut items: Vec<WeightedExpr> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek_char() {
                None => break,
                Some((_, ch)) if Some(ch) == closing => break,
                Some((_, ',')) if stop_on_comma => break,
                Some((pos, ch @ (']' | '>' | ')'))) => {
                    return Err(TidalError::UnmatchedDelimiter { ch, pos });
                }
                Some(_) => {
                    let item = self.parse_item()?;
                    expand_into_seq(item, &mut items);
                }
            }
        }

        if items.is_empty() {
            return Err(TidalError::EmptyPattern);
        }
        if items.len() == 1 && (items[0].weight - 1.0).abs() < 1e-12 {
            Ok(items.pop().expect("single item").expr)
        } else {
            Ok(TidalExpr::Seq(items))
        }
    }

    /// Parse one primary atom/group plus any chained postfix modifiers (`*`, `/`, `@`, `!`, `?`, `(k,n,r)`).
    fn parse_item(&mut self) -> Result<TidalExpr, TidalError> {
        self.skip_ws();
        let mut expr = self.parse_primary()?;

        loop {
            match self.peek_char() {
                Some((_, '*')) => {
                    self.bump_char();
                    let factor = self.parse_positive_f64()?;
                    expr = TidalExpr::Fast(Box::new(expr), factor);
                }
                Some((_, '/')) => {
                    self.bump_char();
                    let factor = self.parse_positive_f64()?;
                    expr = TidalExpr::Slow(Box::new(expr), factor);
                }
                Some((_, '@')) => {
                    self.bump_char();
                    let weight = self.parse_positive_f64()?;
                    expr = TidalExpr::Weight(Box::new(expr), weight);
                }
                Some((_, '!')) => {
                    self.bump_char();
                    let count = self.parse_positive_usize()?;
                    expr = TidalExpr::Replicate(Box::new(expr), count);
                }
                Some((_, '?')) => {
                    self.bump_char();
                    let prob = if self.starts_number() {
                        let p = self.parse_nonneg_f64()?;
                        p.clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    let node_id = self.next_degrade_id;
                    self.next_degrade_id += 1;
                    expr = TidalExpr::Degrade {
                        inner: Box::new(expr),
                        prob,
                        node_id,
                    };
                }
                Some((pos, '(')) => {
                    let (k, n, r) = self.parse_euclidean_args(pos)?;
                    expr = TidalExpr::Euclidean {
                        inner: Box::new(expr),
                        pulses: k,
                        steps: n,
                        rotation: r,
                    };
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<TidalExpr, TidalError> {
        let (pos, ch) = self.peek_char().ok_or(TidalError::UnexpectedEof {
            expected: "note, rest, '[' or '<'",
        })?;

        match ch {
            '[' => {
                self.bump_char();
                let inner = self.parse_stack(Some(']'))?;
                self.skip_ws();
                match self.bump_char() {
                    Some((_, ']')) => Ok(inner),
                    Some((p, c)) => Err(TidalError::UnexpectedChar { ch: c, pos: p }),
                    None => Err(TidalError::UnexpectedEof { expected: "']'" }),
                }
            }
            '<' => {
                self.bump_char();
                let mut choices = Vec::new();
                loop {
                    self.skip_ws();
                    match self.peek_char() {
                        Some((_, '>')) => {
                            self.bump_char();
                            break;
                        }
                        None => return Err(TidalError::UnexpectedEof { expected: "'>'" }),
                        Some(_) => {
                            let item = self.parse_item()?;
                            choices.push(item);
                        }
                    }
                }
                if choices.is_empty() {
                    return Err(TidalError::EmptyPattern);
                }
                if choices.len() == 1 {
                    Ok(choices.pop().expect("single alt"))
                } else {
                    Ok(TidalExpr::Alt(choices))
                }
            }
            '~' => {
                self.bump_char();
                Ok(TidalExpr::Rest)
            }
            _ => self.parse_atom(pos),
        }
    }

    fn parse_atom(&mut self, start_pos: usize) -> Result<TidalExpr, TidalError> {
        let start = self.pos;
        while let Some((_, ch)) = self.peek_char() {
            if ch.is_whitespace()
                || matches!(
                    ch,
                    '[' | ']' | '<' | '>' | ',' | '*' | '/' | '@' | '!' | '?' | '(' | ')'
                )
            {
                break;
            }
            self.bump_char();
        }
        let token = &self.src[start..self.pos];
        if token.is_empty() {
            let ch = self.src[start_pos..].chars().next().unwrap_or('\0');
            return Err(TidalError::UnexpectedChar { ch, pos: start_pos });
        }
        if token == "~" {
            return Ok(TidalExpr::Rest);
        }

        // Support optional inline voice prefix like `pluck:c4` or `bell:e5`
        let (voice, note_part) = if let Some((prefix, rest)) = token.split_once(':') {
            let voice = parse_voice_tag(prefix).ok_or_else(|| TidalError::InvalidToken {
                token: token.to_string(),
                pos: start_pos,
            })?;
            (Some(voice), rest)
        } else {
            (None, token)
        };

        let hz = note_to_hz(note_part).ok_or_else(|| TidalError::InvalidToken {
            token: token.to_string(),
            pos: start_pos,
        })?;
        Ok(TidalExpr::Note { hz, voice })
    }

    fn starts_number(&self) -> bool {
        matches!(self.peek_char(), Some((_, '0'..='9' | '.')))
    }

    fn take_number_raw(&mut self, allow_sign: bool) -> (usize, String) {
        let start_pos = self.pos;
        if allow_sign && matches!(self.peek_char(), Some((_, '-' | '+'))) {
            self.bump_char();
        }
        let mut seen_dot = false;
        while let Some((_, ch)) = self.peek_char() {
            if ch.is_ascii_digit() {
                self.bump_char();
            } else if ch == '.' && !seen_dot {
                seen_dot = true;
                self.bump_char();
            } else {
                break;
            }
        }
        (start_pos, self.src[start_pos..self.pos].to_string())
    }

    fn parse_positive_f64(&mut self) -> Result<f64, TidalError> {
        let (pos, raw) = self.take_number_raw(false);
        let val: f64 = raw.parse().map_err(|_| TidalError::InvalidNumber {
            raw: raw.clone(),
            pos,
        })?;
        if !val.is_finite() || val <= 0.0 {
            return Err(TidalError::InvalidNumber { raw, pos });
        }
        Ok(val)
    }

    fn parse_nonneg_f64(&mut self) -> Result<f64, TidalError> {
        let (pos, raw) = self.take_number_raw(false);
        let val: f64 = raw.parse().map_err(|_| TidalError::InvalidNumber {
            raw: raw.clone(),
            pos,
        })?;
        if !val.is_finite() || val < 0.0 {
            return Err(TidalError::InvalidNumber { raw, pos });
        }
        Ok(val)
    }

    fn parse_positive_usize(&mut self) -> Result<usize, TidalError> {
        let (pos, raw) = self.take_number_raw(false);
        let val: usize = raw.parse().map_err(|_| TidalError::InvalidNumber {
            raw: raw.clone(),
            pos,
        })?;
        if val == 0 {
            return Err(TidalError::InvalidNumber { raw, pos });
        }
        Ok(val)
    }

    fn parse_usize_nonneg(&mut self) -> Result<usize, TidalError> {
        let (pos, raw) = self.take_number_raw(false);
        raw.parse()
            .map_err(|_| TidalError::InvalidNumber { raw, pos })
    }

    fn parse_isize(&mut self) -> Result<isize, TidalError> {
        let (pos, raw) = self.take_number_raw(true);
        raw.parse()
            .map_err(|_| TidalError::InvalidNumber { raw, pos })
    }

    fn parse_euclidean_args(&mut self, open_pos: usize) -> Result<(usize, usize, isize), TidalError> {
        // Consume '('
        self.bump_char();
        self.skip_ws();
        let k = self.parse_usize_nonneg()?;
        self.skip_ws();
        match self.bump_char() {
            Some((_, ',')) => {}
            Some((p, c)) => return Err(TidalError::UnexpectedChar { ch: c, pos: p }),
            None => return Err(TidalError::UnexpectedEof { expected: "','" }),
        }
        self.skip_ws();
        let n = self.parse_usize_nonneg()?;
        self.skip_ws();
        let r = match self.peek_char() {
            Some((_, ',')) => {
                self.bump_char();
                self.skip_ws();
                let rot = self.parse_isize()?;
                self.skip_ws();
                rot
            }
            _ => 0,
        };
        match self.bump_char() {
            Some((_, ')')) => {}
            Some((p, c)) => return Err(TidalError::UnexpectedChar { ch: c, pos: p }),
            None => return Err(TidalError::UnexpectedEof { expected: "')'" }),
        }
        if n == 0 {
            return Err(TidalError::InvalidEuclidean {
                k,
                n,
                pos: open_pos,
            });
        }
        Ok((k, n, r))
    }
}

fn parse_voice_tag(tag: &str) -> Option<VoiceKind> {
    match tag.to_ascii_lowercase().as_str() {
        "sine" => Some(VoiceKind::Sine),
        "tri" | "triangle" => Some(VoiceKind::Triangle),
        "sq" | "square" => Some(VoiceKind::Square),
        "saw" | "saw_lp" => Some(VoiceKind::SawLp {
            cutoff_hz: None,
            q: 1.2,
        }),
        "pluck" | "karplus" | "karplus_pluck" => Some(VoiceKind::KarplusPluck),
        "bell" | "fm_bell" => Some(VoiceKind::FmBell),
        "click" | "haptic" | "haptic_click" => Some(VoiceKind::HapticClick),
        _ => None,
    }
}

/// Expand top-level `Replicate` and `Weight` wrappers into weighted sequence items.
fn expand_into_seq(expr: TidalExpr, out: &mut Vec<WeightedExpr>) {
    match expr {
        TidalExpr::Replicate(inner, count) => {
            for _ in 0..count {
                expand_into_seq((*inner).clone(), out);
            }
        }
        TidalExpr::Weight(inner, w) => match *inner {
            TidalExpr::Replicate(rep_inner, count) => {
                for _ in 0..count {
                    out.push(WeightedExpr {
                        expr: (*rep_inner).clone(),
                        weight: w,
                    });
                }
            }
            other => out.push(WeightedExpr {
                expr: other,
                weight: w,
            }),
        },
        other => out.push(WeightedExpr {
            expr: other,
            weight: 1.0,
        }),
    }
}

// ---------------------------------------------------------------------------
// Exact cycle-span query evaluator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Span {
    start: f64,
    end: f64,
}

impl Span {
    fn intersect(self, other: Span) -> Option<Span> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (end - start > 1e-12).then_some(Span { start, end })
    }
}

#[derive(Debug, Clone)]
struct PatEvent {
    whole: Span,
    part: Span,
    hz: f64,
    voice: VoiceKind,
}

struct EvalCtx {
    default_voice: VoiceKind,
    seed: u64,
}

fn cycle_range(span: Span) -> (i64, i64) {
    let eps = 1e-12;
    let first = (span.start + eps).floor() as i64;
    let last_excl = (span.end - eps).ceil() as i64;
    (first, last_excl.max(first))
}

fn query_expr(expr: &TidalExpr, span: Span, ctx: &EvalCtx) -> Vec<PatEvent> {
    if span.end - span.start <= 1e-12 {
        return Vec::new();
    }

    match expr {
        TidalExpr::Rest => Vec::new(),

        TidalExpr::Note { hz, voice } => {
            let (c0, c1) = cycle_range(span);
            let mut out = Vec::with_capacity((c1 - c0).max(0) as usize);
            for c in c0..c1 {
                let whole = Span {
                    start: c as f64,
                    end: (c + 1) as f64,
                };
                if let Some(part) = whole.intersect(span) {
                    out.push(PatEvent {
                        whole,
                        part,
                        hz: *hz,
                        voice: voice.clone().unwrap_or_else(|| ctx.default_voice.clone()),
                    });
                }
            }
            out
        }

        TidalExpr::Stack(layers) => {
            let mut out = Vec::new();
            for layer in layers {
                out.extend(query_expr(layer, span, ctx));
            }
            out
        }

        TidalExpr::Seq(items) => query_seq(items, span, ctx),

        TidalExpr::Alt(choices) => {
            if choices.is_empty() {
                return Vec::new();
            }
            let n = choices.len() as i64;
            let (c0, c1) = cycle_range(span);
            let mut out = Vec::new();
            for c in c0..c1 {
                let cyc_span = Span {
                    start: c as f64,
                    end: (c + 1) as f64,
                };
                if let Some(sub) = cyc_span.intersect(span) {
                    let choice_idx = c.rem_euclid(n) as usize;
                    let local_cycle = c.div_euclid(n) as f64;
                    let shift = (c as f64) - local_cycle;
                    let local_span = Span {
                        start: sub.start - shift,
                        end: sub.end - shift,
                    };
                    for mut ev in query_expr(&choices[choice_idx], local_span, ctx) {
                        ev.whole.start += shift;
                        ev.whole.end += shift;
                        ev.part.start += shift;
                        ev.part.end += shift;
                        out.push(ev);
                    }
                }
            }
            out
        }

        TidalExpr::Fast(inner, factor) => {
            let f = *factor;
            let scaled = Span {
                start: span.start * f,
                end: span.end * f,
            };
            let mut events = query_expr(inner, scaled, ctx);
            for ev in &mut events {
                ev.whole.start /= f;
                ev.whole.end /= f;
                ev.part.start /= f;
                ev.part.end /= f;
            }
            events
        }

        TidalExpr::Slow(inner, factor) => {
            let f = *factor;
            let scaled = Span {
                start: span.start / f,
                end: span.end / f,
            };
            let mut events = query_expr(inner, scaled, ctx);
            for ev in &mut events {
                ev.whole.start *= f;
                ev.whole.end *= f;
                ev.part.start *= f;
                ev.part.end *= f;
            }
            events
        }

        TidalExpr::Degrade {
            inner,
            prob,
            node_id,
        } => {
            let events = query_expr(inner, span, ctx);
            if *prob <= 0.0 {
                return events;
            }
            if *prob >= 1.0 {
                return Vec::new();
            }
            events
                .into_iter()
                .filter(|ev| {
                    let u = deterministic_unit_float(ctx.seed, *node_id, ev.whole.start, ev.hz);
                    u >= *prob
                })
                .collect()
        }

        TidalExpr::Euclidean {
            inner,
            pulses,
            steps,
            rotation,
        } => {
            let bits = bjorklund(*pulses, *steps, *rotation);
            let items: Vec<WeightedExpr> = bits
                .into_iter()
                .map(|hit| WeightedExpr {
                    expr: if hit {
                        (**inner).clone()
                    } else {
                        TidalExpr::Rest
                    },
                    weight: 1.0,
                })
                .collect();
            query_seq(&items, span, ctx)
        }

        TidalExpr::Replicate(inner, count) => {
            let items: Vec<WeightedExpr> = (0..*count)
                .map(|_| WeightedExpr {
                    expr: (**inner).clone(),
                    weight: 1.0,
                })
                .collect();
            query_seq(&items, span, ctx)
        }

        TidalExpr::Weight(inner, _) => query_expr(inner, span, ctx),
    }
}

fn query_seq(items: &[WeightedExpr], span: Span, ctx: &EvalCtx) -> Vec<PatEvent> {
    let total_weight: f64 = items.iter().map(|i| i.weight).sum();
    if items.is_empty() || total_weight <= 0.0 {
        return Vec::new();
    }

    let (c0, c1) = cycle_range(span);
    let mut out = Vec::new();

    for c in c0..c1 {
        let cf = c as f64;
        let mut cursor = 0.0;
        for item in items {
            let frac_start = cursor / total_weight;
            cursor += item.weight;
            let frac_end = cursor / total_weight;
            let width = frac_end - frac_start;
            if width <= 1e-12 {
                continue;
            }
            let slot = Span {
                start: cf + frac_start,
                end: cf + frac_end,
            };
            if let Some(sub) = slot.intersect(span) {
                let local_span = Span {
                    start: cf + (sub.start - slot.start) / width,
                    end: cf + (sub.end - slot.start) / width,
                };
                for mut ev in query_expr(&item.expr, local_span, ctx) {
                    let mapped_whole_start = slot.start + (ev.whole.start - cf) * width;
                    let mapped_whole_end =
                        (slot.start + (ev.whole.end - cf) * width).min(slot.end);
                    let mapped_part_start = slot.start + (ev.part.start - cf) * width;
                    let mapped_part_end = slot.start + (ev.part.end - cf) * width;
                    ev.whole = Span {
                        start: mapped_whole_start,
                        end: mapped_whole_end,
                    };
                    ev.part = Span {
                        start: mapped_part_start,
                        end: mapped_part_end,
                    };
                    out.push(ev);
                }
            }
        }
    }

    out
}

/// Deterministic SplitMix64 hash -> uniform `[0.0, 1.0)` float.
fn deterministic_unit_float(seed: u64, node_id: u64, whole_start: f64, hz: f64) -> f64 {
    let start_q = (whole_start * 1_000_000.0).round() as i64 as u64;
    let hz_q = (hz * 1000.0).round() as u64;
    let mut x = seed
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        ^ node_id.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ start_q.wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ hz_q.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    x = splitmix64(x);
    ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, eps: f64) {
        assert!(
            (a - b).abs() <= eps,
            "expected {a} to be within {eps} of {b} (diff = {})",
            (a - b).abs()
        );
    }

    #[test]
    fn note_names_sharps_flats_and_hz() {
        approx(note_to_hz("a4").unwrap(), 440.0, 1e-6);
        approx(note_to_hz("A4").unwrap(), 440.0, 1e-6);
        approx(note_to_hz("c4").unwrap(), 261.625_565, 1e-4);
        approx(note_to_hz("c#4").unwrap(), 277.182_631, 1e-4);
        approx(note_to_hz("db4").unwrap(), 277.182_631, 1e-4);
        approx(note_to_hz("bb3").unwrap(), 233.081_881, 1e-4);
        approx(note_to_hz("a#3").unwrap(), 233.081_881, 1e-4);
        approx(note_to_hz("b3").unwrap(), 246.941_651, 1e-4);
        approx(note_to_hz("c").unwrap(), 261.625_565, 1e-4);
        approx(note_to_hz("440hz").unwrap(), 440.0, 1e-6);
        approx(note_to_hz("220.5").unwrap(), 220.5, 1e-6);
        assert!(note_to_hz("h4").is_none());
        assert!(note_to_hz("").is_none());
    }

    #[test]
    fn sequential_timing_has_no_simultaneous_note_bug() {
        let evs = compile_tidal("c4 e4 g4 c5", 1, 1000.0, 42).unwrap();
        assert_eq!(evs.len(), 4);
        for (i, ev) in evs.iter().enumerate() {
            approx(ev.at_ms, i as f64 * 250.0, 1e-6);
            approx(ev.dur_ms, 250.0, 1e-6);
            assert_eq!(ev.cycle, 0);
        }
        // Strictly ascending onsets — never simultaneous!
        for w in evs.windows(2) {
            assert!(w[1].at_ms > w[0].at_ms);
        }
    }

    #[test]
    fn grouping_subdivision_and_rests() {
        let evs = compile_tidal("c4 [e4 g4] ~ c5", 1, 1000.0, 0).unwrap();
        assert_eq!(evs.len(), 4);
        // Slot 0: c4 [0, 250)
        approx(evs[0].at_ms, 0.0, 1e-6);
        approx(evs[0].dur_ms, 250.0, 1e-6);
        // Slot 1: [e4 g4] -> [250, 375) and [375, 500)
        approx(evs[1].at_ms, 250.0, 1e-6);
        approx(evs[1].dur_ms, 125.0, 1e-6);
        approx(evs[2].at_ms, 375.0, 1e-6);
        approx(evs[2].dur_ms, 125.0, 1e-6);
        // Slot 2: ~ rest [500, 750) skipped
        // Slot 3: c5 [750, 1000)
        approx(evs[3].at_ms, 750.0, 1e-6);
        approx(evs[3].dur_ms, 250.0, 1e-6);
    }

    #[test]
    fn alternation_across_cycles() {
        let evs = compile_tidal("<c4 e4 g4>", 4, 1000.0, 0).unwrap();
        assert_eq!(evs.len(), 4);
        let expected_hz = [
            note_to_hz("c4").unwrap(),
            note_to_hz("e4").unwrap(),
            note_to_hz("g4").unwrap(),
            note_to_hz("c4").unwrap(),
        ];
        for (i, ev) in evs.iter().enumerate() {
            approx(ev.at_ms, i as f64 * 1000.0, 1e-6);
            approx(ev.dur_ms, 1000.0, 1e-6);
            approx(ev.hz, expected_hz[i], 1e-5);
            assert_eq!(ev.cycle, i as u32);
        }
    }

    #[test]
    fn polyphony_stacking_comma() {
        let evs = compile_tidal("[c4, e4, g4]", 1, 1000.0, 0).unwrap();
        assert_eq!(evs.len(), 3);
        for ev in &evs {
            approx(ev.at_ms, 0.0, 1e-6);
            approx(ev.dur_ms, 1000.0, 1e-6);
        }
        approx(evs[0].hz, note_to_hz("c4").unwrap(), 1e-5);
        approx(evs[1].hz, note_to_hz("e4").unwrap(), 1e-5);
        approx(evs[2].hz, note_to_hz("g4").unwrap(), 1e-5);
    }

    #[test]
    fn fast_and_slow_modifiers() {
        // *2 speeds up inside the cycle
        let fast_evs = compile_tidal("c4*4", 1, 1000.0, 0).unwrap();
        assert_eq!(fast_evs.len(), 4);
        for (i, ev) in fast_evs.iter().enumerate() {
            approx(ev.at_ms, i as f64 * 250.0, 1e-6);
            approx(ev.dur_ms, 250.0, 1e-6);
        }

        // /2 slows across 2 cycles: c4 on cycle 0, d4 on cycle 1
        let slow_evs = compile_tidal("[c4 d4]/2", 2, 1000.0, 0).unwrap();
        assert_eq!(slow_evs.len(), 2);
        approx(slow_evs[0].at_ms, 0.0, 1e-6);
        approx(slow_evs[0].dur_ms, 1000.0, 1e-6);
        approx(slow_evs[0].hz, note_to_hz("c4").unwrap(), 1e-5);
        approx(slow_evs[1].at_ms, 1000.0, 1e-6);
        approx(slow_evs[1].dur_ms, 1000.0, 1e-6);
        approx(slow_evs[1].hz, note_to_hz("d4").unwrap(), 1e-5);

        // Single note slowed by /2 spans 2 cycles without retriggering on cycle 1
        let held = compile_tidal("a4/2", 2, 1000.0, 0).unwrap();
        assert_eq!(held.len(), 1);
        approx(held[0].at_ms, 0.0, 1e-6);
        approx(held[0].dur_ms, 2000.0, 1e-6);
    }

    #[test]
    fn weight_and_replicate_semantics() {
        // Weight: c4@3 d4 -> 750ms + 250ms
        let weighted = compile_tidal("c4@3 d4", 1, 1000.0, 0).unwrap();
        assert_eq!(weighted.len(), 2);
        approx(weighted[0].at_ms, 0.0, 1e-6);
        approx(weighted[0].dur_ms, 750.0, 1e-6);
        approx(weighted[1].at_ms, 750.0, 1e-6);
        approx(weighted[1].dur_ms, 250.0, 1e-6);

        // Replicate: c4!3 d4 -> 4 equal 250ms slots (distinct from c4*3 d4!)
        let rep = compile_tidal("c4!3 d4", 1, 1000.0, 0).unwrap();
        assert_eq!(rep.len(), 4);
        for (i, ev) in rep.iter().enumerate() {
            approx(ev.at_ms, i as f64 * 250.0, 1e-6);
            approx(ev.dur_ms, 250.0, 1e-6);
        }
        approx(rep[3].hz, note_to_hz("d4").unwrap(), 1e-5);
    }

    #[test]
    fn bjorklund_euclidean_rhythms_and_rotation() {
        // Tresillo (3, 8) -> X . . X . . X .
        assert_eq!(
            bjorklund(3, 8, 0),
            vec![true, false, false, true, false, false, true, false]
        );
        // Cinquillo (5, 8) -> X . X X . X X .
        assert_eq!(
            bjorklund(5, 8, 0),
            vec![true, false, true, true, false, true, true, false]
        );
        // Rotated (3, 8, 1) preserves exactly 3 pulses
        let rot = bjorklund(3, 8, 1);
        assert_eq!(rot.iter().filter(|&&b| b).count(), 3);
        assert_eq!(
            rot,
            vec![false, false, true, false, false, true, false, true]
        );

        let evs = compile_tidal("c#4(3,8)", 1, 800.0, 0).unwrap();
        assert_eq!(evs.len(), 3);
        approx(evs[0].at_ms, 0.0, 1e-6);
        approx(evs[1].at_ms, 300.0, 1e-6);
        approx(evs[2].at_ms, 600.0, 1e-6);
        approx(evs[0].dur_ms, 100.0, 1e-6);
    }

    #[test]
    fn degrade_is_seeded_and_deterministic() {
        let a = compile_tidal("c4*16?", 2, 1000.0, 12345).unwrap();
        let b = compile_tidal("c4*16?", 2, 1000.0, 12345).unwrap();
        let c = compile_tidal("c4*16?", 2, 1000.0, 99999).unwrap();
        assert_eq!(a, b);
        assert!(!a.is_empty() && a.len() < 32);
        assert_ne!(a, c);

        // Extreme probabilities
        assert_eq!(compile_tidal("c4*8?0", 1, 1000.0, 7).unwrap().len(), 8);
        assert_eq!(compile_tidal("c4*8?1", 1, 1000.0, 7).unwrap().len(), 0);
    }

    #[test]
    fn inline_voice_prefix_parses() {
        let evs = compile_tidal("pluck:c4 bell:bb3", 1, 1000.0, 0).unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].voice, VoiceKind::KarplusPluck);
        assert_eq!(evs[1].voice, VoiceKind::FmBell);
    }
}
