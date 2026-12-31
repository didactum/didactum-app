//! Proactive Real-Time Teacher Sight Engine.
//!
//! Consumes settled keyframes from [`crate::cast::CastReceiver`] using a single-flight,
//! latest-frame-wins worker loop so the AI teacher continuously observes the learner's cast
//! screen with zero queue backlog:
//!
//! - While an analysis is in-flight, intermediate minor updates are coalesced so only the very
//!   latest settled frame is analyzed next.
//! - On a major scene jump (`change_score >= MAJOR_SCENE_JUMP_BITS`), any stale in-flight
//!   analysis is preempted immediately via [`tutor::CancelToken`].
//! - Yields cleanly whenever an interactive foreground chat turn is streaming on local GPU.
//! - Maintains a compact rolling timeline of the last 8 factual observations (~150 tokens).
//! - Honors Strict Offline Mode (never spawns cloud CLIs when offline; uses the local engine).

use protocol::clock::{now_millis, now_secs};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use protocol::text::{collapse_whitespace, first_sentence, take_sentences};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, watch, Notify};
use tokio::task::JoinHandle;
use tutor::{
    extract_json_object, strip_code_fence, strip_think_blocks, CancelToken, ChatCompletionMessage,
    TutorError,
};

use crate::background::{self, Endpoint, Job, YieldSignal};

use crate::cast::{
    CastReceiver, CastSnapshot, CastTranscriptEvent, CoachCue, MAJOR_SCENE_JUMP_BITS,
};
use crate::state::{AppEvent, AppState};

pub const EVENT_CAST_SIGHT_UPDATE: &str = protocol::brand_msg!("cast-sight-update");
pub const MAX_TIMELINE_BEATS: usize = 8;
pub const MAX_AUDIO_UTTERANCES: usize = 16;
pub const SIGHT_MAX_TOKENS: u32 = 340;
pub const SIGHT_TEMPERATURE: f32 = 0.2;

pub const SEMANTIC_SKIP_MAX_CHANGE_SCORE: u32 = 12;
pub const SEMANTIC_SKIP_MAX_TILE_DELTA: u8 = 18;
pub const SEMANTIC_SKIP_MIN_OCR_JACCARD: f32 = 0.95;

pub const DEFAULT_VAD_SILENCE_MS: i64 = 650;
pub const DEFAULT_VAD_ENERGY_THRESHOLD: f32 = 0.015;
pub const DEFAULT_VAD_ZCR_MIN: f32 = 0.01;
pub const DEFAULT_VAD_ZCR_MAX: f32 = 0.48;

pub const AUDIO_SOURCE_CAST_SENDER: &str = "cast_sender";
pub const AUDIO_SOURCE_LOCAL_MIC: &str = "local_mic";

const MAX_OCR_CACHE_ENTRIES: usize = 32;
const MAX_AUDIO_GATE_SECS: usize = 30;
const MAX_SESSION_NOTES: usize = 64;
const MAX_SESSION_UTTERANCES: usize = 128;
const MAX_RECAP_SNAPSHOTS: usize = 6;
const RECAP_STOP_TIMEOUT: Duration = Duration::from_secs(5);

const PREEMPT_GRACE: Duration = Duration::from_millis(120);
const YIELD_POLL_INTERVAL: Duration = Duration::from_millis(150);
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(200);
const SIGHT_IMAGE_MAX_DIM: u32 = 1024;
const SIGHT_IMAGE_RECOMPRESS_THRESHOLD: usize = 260 * 1024;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SightStatus {
    Idle,
    Watching,
    Analyzing,
    CaughtUp,
    Paused,
    OfflineUnavailable,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SightVerdict {
    OnTrack,
    Nudge,
    Misconception,
    Milestone,
    Observing,
}

impl SightVerdict {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "on_track" | "ontrack" | "good" | "correct" => Self::OnTrack,
            "nudge" | "hint" | "tip" => Self::Nudge,
            "misconception" | "mistake" | "error" | "check" => Self::Misconception,
            "milestone" | "complete" | "completed" | "breakthrough" => Self::Milestone,
            _ => Self::Observing,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SightFeedback {
    pub snapshot_id: String,
    pub seq: u64,
    pub captured_at: i64,
    pub analyzed_at: i64,
    pub device_name: String,
    pub verdict: SightVerdict,
    pub headline: String,
    pub feedback: String,
    pub observation: String,
    pub suggested_prompt: Option<String>,
    pub topic: Option<String>,
    /// The mistaken belief on screen, when the verdict is a misconception.
    #[serde(default)]
    pub wrong_belief: Option<String>,
}

/// A wrong belief Teacher Sight saw, with what is true instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisconceptionNote {
    pub topic: String,
    pub concept: String,
    pub wrong_belief: String,
    pub correction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SightBeat {
    pub seq: u64,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    pub captured_at: i64,
    pub observation: String,
    pub verdict: SightVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AudioUtterance {
    pub seq: u64,
    pub source: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub is_final: bool,
    pub text: String,
    pub linked_snapshot_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate_hz: u32,
    pub timestamp_ms: i64,
    /// Mono PCM audio samples normalized in `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AudioGateEvent {
    Silence,
    SpeechActive {
        started_at_ms: i64,
        energy: f32,
        zcr: f32,
    },
    UtteranceComplete {
        started_at_ms: i64,
        ended_at_ms: i64,
        sample_rate_hz: u32,
        samples: Vec<f32>,
    },
}

/// Lightweight 650ms energy + Zero-Crossing Rate (ZCR) Voice Activity Detector (VAD)
/// that segments continuous mono PCM chunks into bounded spoken utterances.
#[derive(Debug, Clone)]
pub struct AudioGate {
    silence_hang_ms: i64,
    energy_threshold: f32,
    zcr_min: f32,
    zcr_max: f32,
    in_speech: bool,
    speech_started_ms: i64,
    last_speech_ms: i64,
    sample_rate_hz: u32,
    buffer: Vec<f32>,
}

impl Default for AudioGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioGate {
    pub fn new() -> Self {
        Self::with_config(
            DEFAULT_VAD_SILENCE_MS,
            DEFAULT_VAD_ENERGY_THRESHOLD,
            DEFAULT_VAD_ZCR_MIN,
            DEFAULT_VAD_ZCR_MAX,
        )
    }

    pub fn with_config(
        silence_hang_ms: i64,
        energy_threshold: f32,
        zcr_min: f32,
        zcr_max: f32,
    ) -> Self {
        Self {
            silence_hang_ms: silence_hang_ms.max(1),
            energy_threshold: energy_threshold.max(0.0),
            zcr_min: zcr_min.clamp(0.0, 1.0),
            zcr_max: zcr_max.clamp(0.0, 1.0),
            in_speech: false,
            speech_started_ms: 0,
            last_speech_ms: 0,
            sample_rate_hz: 16_000,
            buffer: Vec::new(),
        }
    }

    pub fn compute_rms_energy(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum_sq: f64 = samples
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        (sum_sq / (samples.len() as f64)).sqrt() as f32
    }

    pub fn compute_zcr(samples: &[f32]) -> f32 {
        if samples.len() < 2 {
            return 0.0;
        }
        let crossings = samples
            .windows(2)
            .filter(|w| (w[0] >= 0.0 && w[1] < 0.0) || (w[0] < 0.0 && w[1] >= 0.0))
            .count();
        crossings as f32 / (samples.len() - 1) as f32
    }

    pub fn is_speech_frame(&self, samples: &[f32]) -> (bool, f32, f32) {
        let energy = Self::compute_rms_energy(samples);
        let zcr = Self::compute_zcr(samples);
        let is_speech = energy >= self.energy_threshold && zcr >= self.zcr_min && zcr <= self.zcr_max;
        (is_speech, energy, zcr)
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    pub fn push(&mut self, chunk: &AudioChunk) -> AudioGateEvent {
        let (is_speech, energy, zcr) = self.is_speech_frame(&chunk.samples);
        let sample_rate = chunk.sample_rate_hz.max(1);
        let dur_ms = ((chunk.samples.len() as i64) * 1000) / i64::from(sample_rate);
        let chunk_end_ms = chunk.timestamp_ms.saturating_add(dur_ms);
        let max_samples = (sample_rate as usize)
            .saturating_mul(MAX_AUDIO_GATE_SECS)
            .max(16_000);

        if is_speech {
            if !self.in_speech {
                self.in_speech = true;
                self.speech_started_ms = chunk.timestamp_ms;
                self.sample_rate_hz = sample_rate;
                self.buffer.clear();
            }
            let remain = max_samples.saturating_sub(self.buffer.len());
            if remain > 0 {
                let take = remain.min(chunk.samples.len());
                self.buffer.extend_from_slice(&chunk.samples[..take]);
            }
            self.last_speech_ms = chunk_end_ms;
            return AudioGateEvent::SpeechActive {
                started_at_ms: self.speech_started_ms,
                energy,
                zcr,
            };
        }

        if self.in_speech {
            let silence_ms = chunk_end_ms.saturating_sub(self.last_speech_ms);
            if silence_ms >= self.silence_hang_ms {
                let started_at_ms = self.speech_started_ms;
                let ended_at_ms = self.last_speech_ms;
                let sample_rate_hz = self.sample_rate_hz;
                let samples = std::mem::take(&mut self.buffer);
                self.in_speech = false;
                return AudioGateEvent::UtteranceComplete {
                    started_at_ms,
                    ended_at_ms,
                    sample_rate_hz,
                    samples,
                };
            }
            let remain = max_samples.saturating_sub(self.buffer.len());
            if remain > 0 {
                let take = remain.min(chunk.samples.len());
                self.buffer.extend_from_slice(&chunk.samples[..take]);
            }
            return AudioGateEvent::SpeechActive {
                started_at_ms: self.speech_started_ms,
                energy,
                zcr,
            };
        }

        AudioGateEvent::Silence
    }

    pub fn flush(&mut self) -> Option<AudioGateEvent> {
        if !self.in_speech || self.buffer.is_empty() {
            self.in_speech = false;
            self.buffer.clear();
            return None;
        }
        let started_at_ms = self.speech_started_ms;
        let ended_at_ms = self.last_speech_ms.max(started_at_ms);
        let sample_rate_hz = self.sample_rate_hz;
        let samples = std::mem::take(&mut self.buffer);
        self.in_speech = false;
        Some(AudioGateEvent::UtteranceComplete {
            started_at_ms,
            ended_at_ms,
            sample_rate_hz,
            samples,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioTranscriberError {
    Unavailable(String),
    PermissionDenied(String),
    Failed(String),
}

impl std::fmt::Display for AudioTranscriberError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "audio transcriber unavailable: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "audio permission denied: {msg}"),
            Self::Failed(msg) => write!(f, "audio transcription failed: {msg}"),
        }
    }
}

impl std::error::Error for AudioTranscriberError {}

/// Pluggable on-device speech-to-text seam. Always degrades cleanly to [`AudioTranscriberError::Unavailable`]
/// when TCC permissions, `Info.plist` keys, or speech runtimes are missing.
pub trait AudioTranscriber: Send + Sync {
    fn is_available(&self) -> bool;

    fn transcribe<'a>(
        &'a self,
        samples: Vec<f32>,
        sample_rate_hz: u32,
        language: String,
    ) -> BoxFuture<'a, Result<String, AudioTranscriberError>>;
}

/// Platform speech transcriber guarded by [`tutor::speech_recognition_available`] so missing
/// `Info.plist` usage descriptions (such as in CLI or test binaries) never crash under macOS TCC.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlatformAudioTranscriber;

impl PlatformAudioTranscriber {
    pub fn new() -> Self {
        Self
    }
}

impl AudioTranscriber for PlatformAudioTranscriber {
    fn is_available(&self) -> bool {
        tutor::speech_recognition_available()
    }

    fn transcribe<'a>(
        &'a self,
        samples: Vec<f32>,
        sample_rate_hz: u32,
        language: String,
    ) -> BoxFuture<'a, Result<String, AudioTranscriberError>> {
        Box::pin(async move {
            if !self.is_available() {
                return Err(AudioTranscriberError::Unavailable(
                    "On-device speech recognition is unavailable (missing macOS privacy description or unsupported host)."
                        .to_string(),
                ));
            }
            // The recognizer blocks until it has heard the whole clip.
            tokio::task::spawn_blocking(move || tutor::transcribe_pcm(&samples, sample_rate_hz, &language))
                .await
                .map_err(|e| AudioTranscriberError::Failed(e.to_string()))?
                .map_err(AudioTranscriberError::Failed)
        })
    }
}

/// Always-unavailable fallback transcriber (never crashes).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableAudioTranscriber;

impl AudioTranscriber for UnavailableAudioTranscriber {
    fn is_available(&self) -> bool {
        false
    }

    fn transcribe<'a>(
        &'a self,
        _samples: Vec<f32>,
        _sample_rate_hz: u32,
        _language: String,
    ) -> BoxFuture<'a, Result<String, AudioTranscriberError>> {
        Box::pin(async move {
            Err(AudioTranscriberError::Unavailable(
                "Speech recognition is disabled or unavailable.".to_string(),
            ))
        })
    }
}

/// Unified Vision + Voice rolling timeline linking spoken utterances to concurrent screen snapshots
/// and caching verbatim Tier-0 ANE OCR per snapshot.
#[derive(Debug, Default, Clone)]
pub struct SensoryTimeline {
    beats: Vec<SightBeat>,
    utterances: Vec<AudioUtterance>,
    next_utterance_seq: u64,
    misconceptions: Vec<(i64, MisconceptionNote)>,
    ocr_by_snapshot: HashMap<String, String>,
    ocr_order: Vec<String>,
    session: SessionLog,
}

/// Everything seen and heard since the last recap; the rolling timeline above keeps only the
/// latest few entries.
#[derive(Debug, Default, Clone)]
struct SessionLog {
    notes: Vec<SightFeedback>,
    utterances: Vec<AudioUtterance>,
    misconceptions: Vec<(i64, MisconceptionNote)>,
}

impl SessionLog {
    fn log_note(&mut self, note: SightFeedback) {
        match self.notes.last_mut() {
            Some(last) if last.seq == note.seq => *last = note,
            _ => self.notes.push(note),
        }
        trim_front(&mut self.notes, MAX_SESSION_NOTES);
    }

    fn log_utterance(&mut self, utt: &AudioUtterance) {
        match self.utterances.iter_mut().rev().find(|u| u.seq == utt.seq) {
            Some(found) => *found = utt.clone(),
            None => self.utterances.push(utt.clone()),
        }
        trim_front(&mut self.utterances, MAX_SESSION_UTTERANCES);
    }

    /// Puts back a session whose recap failed to save, ahead of anything logged since.
    fn restore(&mut self, mut earlier: SessionLog) {
        earlier.notes.append(&mut self.notes);
        earlier.utterances.append(&mut self.utterances);
        earlier.misconceptions.append(&mut self.misconceptions);
        *self = earlier;
    }
}

fn trim_front<T>(items: &mut Vec<T>, max: usize) {
    let excess = items.len().saturating_sub(max);
    items.drain(..excess);
}

/// One finished Cast session, ready to be kept in the learner's Library.
#[derive(Debug, Clone)]
pub struct CastRecap {
    pub device_name: String,
    /// Distinct keyframes with their bytes; `ocr_text` holds what was read on each.
    pub snapshots: Vec<(CastSnapshot, Vec<u8>)>,
    pub notes: Vec<SightFeedback>,
    pub utterances: Vec<AudioUtterance>,
    pub misconceptions: Vec<(i64, MisconceptionNote)>,
}

impl SensoryTimeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn beats(&self) -> &[SightBeat] {
        &self.beats
    }

    pub fn utterances(&self) -> &[AudioUtterance] {
        &self.utterances
    }

    pub fn push_beat(&mut self, beat: SightBeat) {
        if self.beats.last().is_some_and(|b| b.seq == beat.seq) {
            if let Some(last) = self.beats.last_mut() {
                *last = beat;
            }
        } else {
            self.beats.push(beat);
            while self.beats.len() > MAX_TIMELINE_BEATS {
                self.beats.remove(0);
            }
        }
    }

    /// Keeps one note per topic and concept, so re-reading the same screen adds nothing.
    pub fn push_misconception(&mut self, captured_at: i64, note: MisconceptionNote) {
        self.session.misconceptions.push((captured_at, note.clone()));
        self.misconceptions.push((captured_at, note));
        while self.misconceptions.len() > MAX_TIMELINE_BEATS {
            self.misconceptions.remove(0);
        }
    }

    pub fn record_ocr(&mut self, snapshot_id: impl Into<String>, text: impl Into<String>) {
        let id = snapshot_id.into();
        let trimmed = text.into().trim().to_string();
        if id.is_empty() || trimmed.is_empty() {
            return;
        }
        if !self.ocr_by_snapshot.contains_key(&id) {
            self.ocr_order.push(id.clone());
            while self.ocr_order.len() > MAX_OCR_CACHE_ENTRIES {
                let oldest = self.ocr_order.remove(0);
                self.ocr_by_snapshot.remove(&oldest);
            }
        }
        self.ocr_by_snapshot.insert(id, trimmed);
    }

    pub fn ocr_for_snapshot(&self, snapshot_id: &str) -> Option<&str> {
        self.ocr_by_snapshot.get(snapshot_id).map(String::as_str)
    }

    pub fn record_utterance(
        &mut self,
        source: impl Into<String>,
        text: impl Into<String>,
        started_at_ms: i64,
        ended_at_ms: i64,
        is_final: bool,
        linked_snapshot_id: Option<String>,
    ) -> AudioUtterance {
        let source = source.into();
        let clean_source = if source.trim().is_empty() {
            AUDIO_SOURCE_CAST_SENDER.to_string()
        } else {
            source.trim().to_string()
        };
        let clean_text = collapse_whitespace(&text.into());
        let resolved_snapshot = linked_snapshot_id
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.beats.last().and_then(|b| b.snapshot_id.clone()));

        if !is_final {
            if let Some(last) = self.utterances.last_mut() {
                if !last.is_final && last.source == clean_source {
                    last.text = clean_text;
                    last.ended_at_ms = ended_at_ms.max(last.started_at_ms);
                    if resolved_snapshot.is_some() {
                        last.linked_snapshot_id = resolved_snapshot;
                    }
                    self.session.log_utterance(last);
                    return last.clone();
                }
            }
        } else if let Some(last) = self.utterances.last_mut() {
            if !last.is_final && last.source == clean_source {
                last.text = clean_text;
                last.ended_at_ms = ended_at_ms.max(last.started_at_ms);
                last.is_final = true;
                if resolved_snapshot.is_some() {
                    last.linked_snapshot_id = resolved_snapshot;
                }
                self.session.log_utterance(last);
                return last.clone();
            }
        }

        self.next_utterance_seq = self.next_utterance_seq.saturating_add(1);
        let utt = AudioUtterance {
            seq: self.next_utterance_seq,
            source: clean_source,
            started_at_ms,
            ended_at_ms: ended_at_ms.max(started_at_ms),
            is_final,
            text: clean_text,
            linked_snapshot_id: resolved_snapshot,
        };
        self.utterances.push(utt.clone());
        self.session.log_utterance(&utt);
        while self.utterances.len() > MAX_AUDIO_UTTERANCES {
            self.utterances.remove(0);
        }
        utt
    }

    pub fn recent_utterances(&self, max_items: usize) -> Vec<AudioUtterance> {
        let start = self.utterances.len().saturating_sub(max_items);
        self.utterances[start..].to_vec()
    }

    pub fn fused_context_summary(&self, current_feedback: Option<&SightFeedback>) -> Option<String> {
        if self.beats.is_empty() && self.utterances.is_empty() && current_feedback.is_none() {
            return None;
        }
        let mut lines = Vec::new();
        for beat in self.beats.iter().rev().take(4).rev() {
            lines.push(format!("- Frame #{}: {}", beat.seq, beat.observation));
        }
        for utt in self.utterances.iter().rev().take(6).rev() {
            if utt.text.is_empty() {
                continue;
            }
            match &utt.linked_snapshot_id {
                Some(snap_id) => lines.push(format!(
                    "- Learner said ({}, screen {}): \"{}\"",
                    utt.source, snap_id, utt.text
                )),
                None => lines.push(format!("- Learner said ({}): \"{}\"", utt.source, utt.text)),
            }
        }
        if let Some(fb) = current_feedback {
            lines.push(format!("Latest coach note: {} — {}", fb.headline, fb.feedback));
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    pub fn clear(&mut self) {
        self.beats.clear();
        self.utterances.clear();
        self.next_utterance_seq = 0;
        self.misconceptions.clear();
        self.ocr_by_snapshot.clear();
        self.ocr_order.clear();
        self.session = SessionLog::default();
    }
}

/// Computes token-level Jaccard similarity between two OCR text extracts.
/// Returns `0.0` when either side has no recognized tokens so blank or diagram-only frames
/// never falsely trigger semantic VLM skipping.
pub fn ocr_jaccard(prev: &str, curr: &str) -> f32 {
    let a: HashSet<String> = prev
        .split_whitespace()
        .map(|tok| tok.to_ascii_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect();
    let b: HashSet<String> = curr
        .split_whitespace()
        .map(|tok| tok.to_ascii_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(&b).count() as f32;
    let union = a.union(&b).count() as f32;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Tier-0 semantic gating rule: skip Tier-1 VLM inference when visual delta is minor AND
/// on-device ANE OCR confirms the visible text is >95% unchanged.
pub fn should_skip_vlm_semantic(
    change_score: u32,
    tile_max_delta: u8,
    prev_ocr: Option<&str>,
    curr_ocr: Option<&str>,
) -> bool {
    let (Some(prev), Some(curr)) = (prev_ocr, curr_ocr) else {
        return false;
    };
    change_score < SEMANTIC_SKIP_MAX_CHANGE_SCORE
        && tile_max_delta < SEMANTIC_SKIP_MAX_TILE_DELTA
        && ocr_jaccard(prev, curr) > SEMANTIC_SKIP_MIN_OCR_JACCARD
}

/// Compact serializable entry exported from [`SensoryTimeline`] (beats, utterances, misconceptions)
/// for full-session Cast-to-Interactive-Deck synthesis.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SensoryObservation {
    /// `"visual"` (Teacher Sight frame beat), `"voice"` (spoken think-aloud utterance) or
    /// `"misconception"` (a wrong belief and its correction).
    pub source: String,
    pub seq: u64,
    pub captured_at: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CastSightState {
    pub status: SightStatus,
    pub enabled: bool,
    pub last_analyzed_seq: u64,
    pub latest_settled_seq: u64,
    pub lag_frames: u64,
    pub last_analyzed_at: Option<i64>,
    pub last_latency_ms: Option<u64>,
    pub current_feedback: Option<SightFeedback>,
    pub timeline: Vec<SightBeat>,
    #[serde(default)]
    pub recent_utterances: Vec<AudioUtterance>,
    #[serde(default)]
    pub last_ocr_text: Option<String>,
    #[serde(default)]
    pub vlm_calls: u64,
    #[serde(default)]
    pub vlm_skipped_semantic: u64,
    pub error: Option<String>,
}

impl Default for CastSightState {
    fn default() -> Self {
        Self {
            status: SightStatus::Idle,
            enabled: true,
            last_analyzed_seq: 0,
            latest_settled_seq: 0,
            lag_frames: 0,
            last_analyzed_at: None,
            last_latency_ms: None,
            current_feedback: None,
            timeline: Vec::new(),
            recent_utterances: Vec::new(),
            last_ocr_text: None,
            vlm_calls: 0,
            vlm_skipped_semantic: 0,
            error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SightAnalysisRequest {
    pub snapshot: CastSnapshot,
    pub image_bytes: Vec<u8>,
    pub timeline: Vec<SightBeat>,
    pub ocr_text: Option<String>,
    pub recent_utterances: Vec<AudioUtterance>,
    pub language: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SightAnalysisOutput {
    pub verdict: SightVerdict,
    pub headline: String,
    pub feedback: String,
    pub observation: String,
    pub suggested_prompt: Option<String>,
    pub topic: Option<String>,
    pub misconception: Option<MisconceptionNote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SightAnalyzeError {
    Cancelled,
    OfflineUnavailable(String),
    BackendBusy,
    Failed(String),
}

impl std::fmt::Display for SightAnalyzeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "sight analysis cancelled"),
            Self::OfflineUnavailable(msg) => write!(f, "{msg}"),
            Self::BackendBusy => write!(f, "tutor engine busy"),
            Self::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for SightAnalyzeError {}

/// Pluggable multimodal sight analyzer (implemented by [`AppSightAnalyzer`] in production and
/// deterministic mock analyzers in tests).
pub trait SightAnalyzer: Send + Sync {
    fn analyze<'a>(
        &'a self,
        req: SightAnalysisRequest,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>>;

    /// Returns `true` when interactive foreground chat is actively streaming so background sight
    /// yields cleanly instead of contending for local GPU resources.
    fn should_yield(&self) -> bool {
        false
    }

    /// Saves a wrong belief to the learner's library so it can be revisited.
    fn persist_misconception(&self, _note: &MisconceptionNote) -> Result<(), String> {
        Ok(())
    }

    /// Keeps a finished session in the learner's Library.
    fn persist_recap(&self, _recap: &CastRecap) -> Result<(), String> {
        Ok(())
    }

    /// Keeps a finished session in a specific learner's Library (`(db, blobs)` captured prior to
    /// a profile switch).
    fn persist_recap_to_profile(
        &self,
        _db: &db::DidactumDb,
        _blobs: &Arc<content::BlobStore>,
        recap: &CastRecap,
    ) -> Result<(), String> {
        self.persist_recap(recap)
    }

    /// Preferred language of the active learner (e.g. `"English"`, `"Spanish"`, `"ja"`).
    fn learner_language(&self) -> String {
        "English".to_string()
    }

    /// Tier-0 on-device ANE OCR (0% Metal GPU) run before Tier-1 VLM on all engines.
    /// Defaults to [`tutor::ocr_image_text`] in a blocking pool; tests may override for
    /// deterministic semantic-gating checks.
    fn extract_ocr<'a>(&'a self, image_bytes: Vec<u8>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                tutor::ocr_image_text(&image_bytes)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .await
            .ok()
            .flatten()
        })
    }
}

struct SightRuntime {
    stop_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
    recap_task: JoinHandle<()>,
}

/// Turns what a session left behind into a [`CastRecap`], each part of it exactly once.
#[derive(Clone)]
struct RecapRecorder {
    sensory: Arc<Mutex<SensoryTimeline>>,
    receiver: Arc<CastReceiver>,
    /// Snapshot ids already covered by a recap; the receiver keeps them after a session ends.
    recapped: Arc<Mutex<HashSet<String>>>,
}

struct PendingRecap {
    device_name: String,
    selected: Vec<CastSnapshot>,
    snapshot_ids: Vec<String>,
    notes: Vec<SightFeedback>,
    utterances: Vec<AudioUtterance>,
    log: SessionLog,
}

struct TakenRecap {
    recap: CastRecap,
    snapshot_ids: Vec<String>,
    log: SessionLog,
}

/// Session state taken under in-memory locks for lock-free disk reads and recap persistence.
pub struct PreparedRecap {
    recorder: RecapRecorder,
    analyzer: Arc<dyn SightAnalyzer>,
    pending: PendingRecap,
}

impl PreparedRecap {
    /// Reads snapshot bytes and persists the recap outside all synchronous mutex guards.
    pub fn persist(self) {
        let taken = RecapRecorder::read_pending_snapshots(self.pending);
        self.recorder.persist(self.analyzer.as_ref(), taken);
    }

    /// Reads snapshot bytes and persists the recap into an explicit learner's `(db, blobs)`
    /// outside all synchronous mutex guards.
    pub fn persist_to_profile(
        self,
        db: &db::DidactumDb,
        blobs: &Arc<content::BlobStore>,
    ) {
        let taken = RecapRecorder::read_pending_snapshots(self.pending);
        self.recorder.persist_with(taken, |recap| {
            self.analyzer.persist_recap_to_profile(db, blobs, recap)
        });
    }
}

impl RecapRecorder {
    fn take_pending(&self) -> Option<PendingRecap> {
        let all_snapshots = self.receiver.list_snapshots();
        let (fresh, notes, utterances, snapshot_ids, log, ocr_by_id) = {
            let mut recapped = self.recapped.lock().unwrap_or_else(PoisonError::into_inner);
            let fresh: Vec<CastSnapshot> = all_snapshots
                .into_iter()
                .filter(|s| !recapped.contains(&s.id))
                .collect();
            let mut sensory = self.sensory.lock().unwrap_or_else(PoisonError::into_inner);
            let log = std::mem::take(&mut sensory.session);
            // An analysis that finished after its frame was already recapped adds no second lesson.
            let notes: Vec<SightFeedback> = log
                .notes
                .iter()
                .filter(|n| !recapped.contains(&n.snapshot_id))
                .cloned()
                .collect();
            let utterances: Vec<AudioUtterance> = log
                .utterances
                .iter()
                .filter(|u| u.is_final && !u.text.is_empty())
                .cloned()
                .collect();
            if fresh.is_empty() && notes.is_empty() && utterances.is_empty() {
                return None;
            }
            let snapshot_ids: Vec<String> = fresh.iter().map(|s| s.id.clone()).collect();
            let ocr_by_id: HashMap<String, String> = fresh
                .iter()
                .filter_map(|s| {
                    sensory
                        .ocr_for_snapshot(&s.id)
                        .map(|text| (s.id.clone(), text.to_string()))
                })
                .collect();
            recapped.extend(snapshot_ids.iter().cloned());
            (fresh, notes, utterances, snapshot_ids, log, ocr_by_id)
        };
        let device_name = fresh
            .last()
            .map(|s| s.device_name.clone())
            .or_else(|| notes.last().map(|n| n.device_name.clone()))
            .unwrap_or_default();
        let mut selected = crate::cast::select_diverse_snapshots(&fresh, MAX_RECAP_SNAPSHOTS);
        for snap in &mut selected {
            if let Some(text) = ocr_by_id.get(&snap.id) {
                snap.ocr_text = Some(text.clone());
            }
        }
        Some(PendingRecap {
            device_name,
            selected,
            snapshot_ids,
            notes,
            utterances,
            log,
        })
    }

    fn read_pending_snapshots(pending: PendingRecap) -> TakenRecap {
        let snapshots: Vec<(CastSnapshot, Vec<u8>)> = pending
            .selected
            .into_iter()
            .filter_map(|snap| {
                let bytes = std::fs::read(&snap.path).ok().filter(|b| !b.is_empty())?;
                Some((snap, bytes))
            })
            .collect();
        let recap = CastRecap {
            device_name: pending.device_name,
            snapshots,
            notes: pending.notes,
            utterances: pending.utterances,
            misconceptions: pending.log.misconceptions.clone(),
        };
        TakenRecap {
            recap,
            snapshot_ids: pending.snapshot_ids,
            log: pending.log,
        }
    }

    #[allow(dead_code)]
    fn take(&self) -> Option<TakenRecap> {
        self.take_pending().map(Self::read_pending_snapshots)
    }

    fn persist_with(
        &self,
        taken: TakenRecap,
        op: impl FnOnce(&CastRecap) -> Result<(), String>,
    ) {
        if let Err(error) = op(&taken.recap) {
            tracing::warn!(%error, "failed to save cast recap");
            let mut recapped = self.recapped.lock().unwrap_or_else(PoisonError::into_inner);
            for id in &taken.snapshot_ids {
                recapped.remove(id);
            }
            self.sensory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .session
                .restore(taken.log);
        }
    }

    fn persist(&self, analyzer: &dyn SightAnalyzer, taken: TakenRecap) {
        self.persist_with(taken, |recap| analyzer.persist_recap(recap));
    }

    /// Reads the text of frames Teacher Sight never got to, then saves the session.
    async fn save(&self, analyzer: &Arc<dyn SightAnalyzer>) {
        let Some(pending) = self.take_pending() else {
            return;
        };
        let Ok(mut taken) =
            tokio::task::spawn_blocking(move || Self::read_pending_snapshots(pending)).await
        else {
            return;
        };
        for (snap, bytes) in &mut taken.recap.snapshots {
            if snap.ocr_text.is_none() {
                snap.ocr_text = analyzer.extract_ocr(bytes.clone()).await;
            }
        }
        let recorder = self.clone();
        let analyzer = Arc::clone(analyzer);
        let _ = tokio::task::spawn_blocking(move || recorder.persist(analyzer.as_ref(), taken))
            .await;
    }
}

pub type SensoryPresence = CastSightEngine;

pub struct CastSightEngine {
    state: Arc<Mutex<CastSightState>>,
    sensory: Arc<Mutex<SensoryTimeline>>,
    event_tx: broadcast::Sender<AppEvent>,
    receiver: Arc<CastReceiver>,
    runtime: tokio::sync::Mutex<Option<SightRuntime>>,
    recorder: RecapRecorder,
    analyzer: Mutex<Option<Arc<dyn SightAnalyzer>>>,
    manual_trigger: Arc<Notify>,
    voice_trigger: Arc<Notify>,
    resume_notify: Arc<Notify>,
    force_analyze: Arc<AtomicBool>,
    last_attempted_seq: Arc<AtomicU64>,
    voice_seq_pending: Arc<AtomicU64>,
    paused_flag: Arc<AtomicBool>,
    enabled_flag: Arc<AtomicBool>,
}

impl CastSightEngine {
    pub fn new(receiver: Arc<CastReceiver>, event_tx: broadcast::Sender<AppEvent>) -> Self {
        let initial_enabled = receiver.status().sight_enabled;
        let sensory = Arc::new(Mutex::new(SensoryTimeline::new()));
        let recorder = RecapRecorder {
            sensory: Arc::clone(&sensory),
            receiver: Arc::clone(&receiver),
            recapped: Arc::default(),
        };
        Self {
            state: Arc::new(Mutex::new(CastSightState {
                enabled: initial_enabled,
                ..CastSightState::default()
            })),
            sensory,
            event_tx,
            receiver,
            runtime: tokio::sync::Mutex::new(None),
            recorder,
            analyzer: Mutex::new(None),
            manual_trigger: Arc::new(Notify::new()),
            voice_trigger: Arc::new(Notify::new()),
            resume_notify: Arc::new(Notify::new()),
            force_analyze: Arc::new(AtomicBool::new(false)),
            last_attempted_seq: Arc::new(AtomicU64::new(0)),
            voice_seq_pending: Arc::new(AtomicU64::new(0)),
            paused_flag: Arc::new(AtomicBool::new(false)),
            enabled_flag: Arc::new(AtomicBool::new(initial_enabled)),
        }
    }

    pub fn status(&self) -> CastSightState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts the proactive background sight worker if not already running.
    pub async fn start(&self, analyzer: Arc<dyn SightAnalyzer>) -> CastSightState {
        let mut rt_guard = self.runtime.lock().await;
        if rt_guard.is_some() {
            return self.status();
        }

        let enabled = self.enabled_flag.load(Ordering::SeqCst);
        let paused = self.paused_flag.load(Ordering::SeqCst);
        let next_status = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.enabled = enabled;
            guard.error = None;
            guard.status = if !enabled {
                SightStatus::Idle
            } else if paused {
                SightStatus::Paused
            } else if guard.last_analyzed_seq > 0 && guard.lag_frames == 0 {
                SightStatus::CaughtUp
            } else {
                SightStatus::Watching
            };
            guard.clone()
        };
        self.emit_state(next_status.clone());

        *self.analyzer.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&analyzer));
        let (stop_tx, stop_rx) = watch::channel(false);
        let recap_task = {
            let recorder = self.recorder.clone();
            let analyzer = Arc::clone(&analyzer);
            let mut gone_rx = self.receiver.subscribe_sender_gone();
            let mut stop_rx = stop_rx.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        gone = gone_rx.changed() => {
                            if gone.is_err() {
                                break;
                            }
                            recorder.save(&analyzer).await;
                        }
                    }
                }
            })
        };
        let settled_rx = self.receiver.subscribe_settled();
        let transcript_rx = self.receiver.subscribe_transcript();
        let ctx = WorkerCtx {
            state: Arc::clone(&self.state),
            sensory: Arc::clone(&self.sensory),
            event_tx: self.event_tx.clone(),
            receiver: Arc::clone(&self.receiver),
            analyzer,
            manual_trigger: Arc::clone(&self.manual_trigger),
            voice_trigger: Arc::clone(&self.voice_trigger),
            resume_notify: Arc::clone(&self.resume_notify),
            force_analyze: Arc::clone(&self.force_analyze),
            last_attempted_seq: Arc::clone(&self.last_attempted_seq),
            voice_seq_pending: Arc::clone(&self.voice_seq_pending),
            paused_flag: Arc::clone(&self.paused_flag),
            enabled_flag: Arc::clone(&self.enabled_flag),
        };
        let task = tokio::spawn(async move {
            run_sight_worker(ctx, settled_rx, transcript_rx, stop_rx).await;
        });

        *rt_guard = Some(SightRuntime { stop_tx, task, recap_task });
        next_status
    }

    /// Takes any un-recapped session state under in-memory locks without performing disk I/O,
    /// returning a [`PreparedRecap`] that can be persisted off mutexes and hot paths.
    pub fn take_recap_for_persist(&self) -> Option<PreparedRecap> {
        let analyzer = self.analyzer.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
        let pending = self.recorder.take_pending()?;
        Some(PreparedRecap {
            recorder: self.recorder.clone(),
            analyzer,
            pending,
        })
    }

    /// Saves the session without waiting for OCR, for a caller about to swap the Library.
    /// Reads snapshot files and persists outside synchronous mutex guards, offloading onto
    /// `tokio::task::spawn_blocking` when called within a Tokio runtime.
    pub fn save_recap_now(&self) {
        let Some(prepared) = self.take_recap_for_persist() else {
            return;
        };
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || prepared.persist());
        } else {
            prepared.persist();
        }
    }

    /// Stops the background sight worker, saves the session's recap and transitions to `idle`.
    pub async fn stop(&self) -> CastSightState {
        let runtime = {
            let mut rt_guard = self.runtime.lock().await;
            rt_guard.take()
        };
        if let Some(rt) = runtime {
            let _ = rt.stop_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), rt.task).await;
            let _ = tokio::time::timeout(RECAP_STOP_TIMEOUT, rt.recap_task).await;
        }
        let analyzer = self.analyzer.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(analyzer) = analyzer {
            self.recorder.save(&analyzer).await;
        }
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.status = SightStatus::Idle;
            guard.clone()
        };
        self.emit_state(next.clone());
        next
    }

    /// Syncs `enabled` with `CastReceiver::sight_enabled` and starts the worker if Cast is running.
    pub async fn set_enabled(
        &self,
        enabled: bool,
        analyzer: Option<Arc<dyn SightAnalyzer>>,
    ) -> CastSightState {
        self.enabled_flag.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.receiver.publish_coach_cue(None);
        }
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.enabled = enabled;
            if !enabled {
                guard.status = SightStatus::Idle;
            } else if self.paused_flag.load(Ordering::SeqCst) {
                guard.status = SightStatus::Paused;
            } else if guard.last_analyzed_seq > 0 && guard.lag_frames == 0 {
                guard.status = SightStatus::CaughtUp;
            } else {
                guard.status = SightStatus::Watching;
            }
            guard.clone()
        };
        self.emit_state(next.clone());
        self.resume_notify.notify_waiters();

        if enabled {
            if let Some(an) = analyzer {
                if self.receiver.status().running {
                    return self.start(an).await;
                }
            }
        }
        next
    }

    /// Pauses or resumes proactive background analysis without stopping the Cast receiver.
    pub fn set_paused(&self, paused: bool) -> CastSightState {
        self.paused_flag.store(paused, Ordering::SeqCst);
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if paused {
                guard.status = SightStatus::Paused;
            } else if !guard.enabled {
                guard.status = SightStatus::Idle;
            } else if guard.last_analyzed_seq > 0 && guard.lag_frames == 0 {
                guard.status = SightStatus::CaughtUp;
            } else {
                guard.status = SightStatus::Watching;
            }
            guard.clone()
        };
        self.emit_state(next.clone());
        self.resume_notify.notify_waiters();
        next
    }

    /// Requests immediate analysis of the latest settled frame (even if already analyzed or
    /// recovering from a previous offline/error state).
    pub fn analyze_now(&self) -> CastSightState {
        self.force_analyze.store(true, Ordering::SeqCst);
        self.manual_trigger.notify_one();
        self.status()
    }

    /// Dismisses the currently displayed feedback card while keeping the rolling timeline intact.
    pub fn dismiss(&self) -> CastSightState {
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.current_feedback = None;
            guard.clone()
        };
        self.receiver.publish_coach_cue(None);
        self.emit_state(next.clone());
        next
    }

    /// Clears all proactive sight feedback, rolling observations, voice utterances, errors,
    /// and sequence counters.
    pub fn clear(&self) -> CastSightState {
        self.last_attempted_seq.store(0, Ordering::SeqCst);
        self.voice_seq_pending.store(0, Ordering::SeqCst);
        self.sensory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.last_analyzed_seq = 0;
            guard.latest_settled_seq = 0;
            guard.lag_frames = 0;
            guard.last_analyzed_at = None;
            guard.last_latency_ms = None;
            guard.current_feedback = None;
            guard.timeline.clear();
            guard.recent_utterances.clear();
            guard.last_ocr_text = None;
            guard.vlm_calls = 0;
            guard.vlm_skipped_semantic = 0;
            guard.error = None;
            if guard.status != SightStatus::Idle && guard.status != SightStatus::Paused {
                guard.status = SightStatus::Watching;
            }
            guard.clone()
        };
        self.receiver.publish_coach_cue(None);
        self.emit_state(next.clone());
        next
    }

    /// Records a spoken think-aloud utterance into the unified [`SensoryTimeline`], automatically
    /// linking it to the currently active cast snapshot. Final utterances wake the Sight worker
    /// so Vision + Voice fuse proactively.
    pub fn record_utterance(
        &self,
        source: impl Into<String>,
        text: impl Into<String>,
        is_final: bool,
        started_at_ms: i64,
        ended_at_ms: i64,
    ) -> AudioUtterance {
        let now = now_millis();
        let start = if started_at_ms > 0 { started_at_ms } else { now };
        let end = if ended_at_ms >= start { ended_at_ms } else { now.max(start) };
        let active_snap_id = self
            .receiver
            .latest_settled()
            .map(|s| s.id)
            .or_else(|| self.receiver.list_snapshots().last().map(|s| s.id.clone()));

        let (utt, recent) = {
            let mut timeline = self
                .sensory
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let utt = timeline.record_utterance(source, text, start, end, is_final, active_snap_id);
            let recent = timeline.recent_utterances(MAX_AUDIO_UTTERANCES);
            (utt, recent)
        };

        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.recent_utterances = recent;
            guard.clone()
        };
        self.emit_state(next);

        if is_final && !utt.text.is_empty() {
            self.voice_seq_pending.store(utt.seq, Ordering::SeqCst);
            self.voice_trigger.notify_one();
        }
        utt
    }

    /// Convenience helper recording a final voice observation into the unified [`SensoryTimeline`].
    pub fn record_voice_observation(&self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let now = now_millis();
        let _ = self.record_utterance("voice", trimmed, true, now, now);
    }

    /// Exports the unified visual + voice observations from [`SensoryTimeline`] in chronological
    /// order for full-session Cast-to-Interactive-Deck synthesis.
    pub fn sensory_observations(&self) -> Vec<SensoryObservation> {
        let timeline = self
            .sensory
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut observations: Vec<SensoryObservation> = timeline
            .beats()
            .iter()
            .map(|beat| SensoryObservation {
                source: "visual".to_string(),
                seq: beat.seq,
                captured_at: beat.captured_at,
                text: beat.observation.clone(),
            })
            .collect();
        for utt in timeline.utterances() {
            if !utt.text.trim().is_empty() {
                observations.push(SensoryObservation {
                    source: "voice".to_string(),
                    seq: utt.seq,
                    captured_at: utt.ended_at_ms / 1000,
                    text: utt.text.clone(),
                });
            }
        }
        for (i, (captured_at, note)) in timeline.misconceptions.iter().enumerate() {
            observations.push(SensoryObservation {
                source: "misconception".to_string(),
                seq: i as u64 + 1,
                captured_at: *captured_at,
                text: format!(
                    "{}: learner believes \"{}\"; correct: \"{}\"",
                    note.concept, note.wrong_belief, note.correction
                ),
            });
        }
        observations.sort_by_key(|o| (o.captured_at, o.seq));
        observations
    }

    /// Returns cached Tier-0 ANE OCR text for a snapshot, if previously extracted.
    pub fn ocr_for_snapshot(&self, snapshot_id: &str) -> Option<String> {
        self.sensory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ocr_for_snapshot(snapshot_id)
            .map(str::to_string)
    }

    /// Returns `true` when spoken think-aloud utterances have been recorded in this session.
    pub fn has_recent_utterances(&self) -> bool {
        !self
            .sensory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .utterances()
            .is_empty()
    }

    /// Compact fused summary of recent proactive observations + spoken utterances for enriching
    /// interactive tutor turns.
    pub fn rolling_context_summary(&self) -> Option<String> {
        let feedback = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current_feedback
            .clone();
        let timeline = self
            .sensory
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        timeline.fused_context_summary(feedback.as_ref())
    }

    fn emit_state(&self, state: CastSightState) {
        let _ = self.event_tx.send(AppEvent::CastSightUpdate(state));
    }
}

struct WorkerCtx {
    state: Arc<Mutex<CastSightState>>,
    sensory: Arc<Mutex<SensoryTimeline>>,
    event_tx: broadcast::Sender<AppEvent>,
    receiver: Arc<CastReceiver>,
    analyzer: Arc<dyn SightAnalyzer>,
    manual_trigger: Arc<Notify>,
    voice_trigger: Arc<Notify>,
    resume_notify: Arc<Notify>,
    force_analyze: Arc<AtomicBool>,
    last_attempted_seq: Arc<AtomicU64>,
    voice_seq_pending: Arc<AtomicU64>,
    paused_flag: Arc<AtomicBool>,
    enabled_flag: Arc<AtomicBool>,
}

impl WorkerCtx {
    fn emit(&self, state: CastSightState) {
        let _ = self.event_tx.send(AppEvent::CastSightUpdate(state));
    }

    fn update_state<F>(&self, f: F) -> CastSightState
    where
        F: FnOnce(&mut CastSightState),
    {
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut guard);
            guard.clone()
        };
        self.emit(next.clone());
        next
    }

    fn record_settled_seq(&self, seq: u64) {
        self.update_state(|st| {
            if seq > st.latest_settled_seq {
                st.latest_settled_seq = seq;
            }
            st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
        });
    }

    fn record_incoming_transcript(&self, ev: CastTranscriptEvent, fallback_snap_id: Option<String>) {
        let active_snap_id = self
            .receiver
            .latest_settled()
            .map(|s| s.id)
            .or(fallback_snap_id)
            .or_else(|| self.receiver.list_snapshots().last().map(|s| s.id.clone()));
        let (utt, recent) = {
            let mut timeline = self.sensory.lock().unwrap_or_else(PoisonError::into_inner);
            let utt = timeline.record_utterance(
                ev.source,
                ev.text,
                ev.started_at_ms,
                ev.ended_at_ms,
                ev.is_final,
                active_snap_id,
            );
            let recent = timeline.recent_utterances(MAX_AUDIO_UTTERANCES);
            (utt, recent)
        };
        self.update_state(|st| {
            st.recent_utterances = recent;
        });
        if ev.is_final && !utt.text.is_empty() {
            self.voice_seq_pending.store(utt.seq, Ordering::SeqCst);
        }
    }
}

async fn run_sight_worker(
    ctx: WorkerCtx,
    mut settled_rx: watch::Receiver<Option<CastSnapshot>>,
    mut transcript_rx: broadcast::Receiver<CastTranscriptEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut pending_snap: Option<CastSnapshot> = settled_rx.borrow_and_update().clone();
    let mut last_vlm_ocr: Option<String> = None;
    let mut last_analyzed_voice_seq: u64 = 0;
    // Topic + concept pairs already saved this cast session.
    let mut saved_misconceptions: HashSet<(String, String)> = HashSet::new();

    loop {
        if *stop_rx.borrow() {
            break;
        }

        // Drain any pending spoken transcripts before deciding whether to run analysis.
        while let Ok(ev) = transcript_rx.try_recv() {
            let fallback = pending_snap.as_ref().map(|s| s.id.clone());
            ctx.record_incoming_transcript(ev, fallback);
        }

        // Always pull the very latest settled frame from the watch channel if updated.
        if settled_rx.has_changed().unwrap_or(false) {
            if let Some(latest) = settled_rx.borrow_and_update().clone() {
                ctx.record_settled_seq(latest.seq);
                pending_snap = Some(latest);
            }
        } else if pending_snap.is_none() {
            if let Some(latest) = ctx.receiver.latest_settled() {
                pending_snap = Some(latest);
            }
        }

        let enabled = ctx.enabled_flag.load(Ordering::SeqCst);
        let paused = ctx.paused_flag.load(Ordering::SeqCst);
        let forced = ctx.force_analyze.swap(false, Ordering::SeqCst);

        if let Some(ref snap) = pending_snap {
            let needs_seq_update = {
                let g = ctx.state.lock().unwrap_or_else(PoisonError::into_inner);
                snap.seq > g.latest_settled_seq
            };
            if needs_seq_update {
                ctx.record_settled_seq(snap.seq);
            }
        }

        let last_analyzed = ctx
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_analyzed_seq;
        let last_attempted = ctx.last_attempted_seq.load(Ordering::SeqCst);
        let current_voice_seq = ctx.voice_seq_pending.load(Ordering::SeqCst);
        let has_new_voice = current_voice_seq > last_analyzed_voice_seq;

        let target_snap = match (&pending_snap, enabled, paused, forced, has_new_voice) {
            (Some(snap), true, false, true, _) => Some(snap.clone()),
            (Some(snap), true, true, true, _) => Some(snap.clone()),
            (Some(snap), true, false, false, true) => Some(snap.clone()),
            (Some(snap), true, false, false, false)
                if snap.seq > last_analyzed && snap.seq > last_attempted =>
            {
                Some(snap.clone())
            }
            _ => None,
        };

        let Some(snap) = target_snap else {
            // Wait reactively for a new settled frame, spoken transcript, manual trigger, resume, or shutdown.
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                res = settled_rx.changed() => {
                    match res {
                        Ok(()) => {
                            if let Some(latest) = settled_rx.borrow_and_update().clone() {
                                ctx.record_settled_seq(latest.seq);
                                pending_snap = Some(latest);
                            } else {
                                pending_snap = None;
                                last_vlm_ocr = None;
                                ctx.last_attempted_seq.store(0, Ordering::SeqCst);
                            }
                        }
                        Err(_) => break,
                    }
                }
                res = transcript_rx.recv() => {
                    if let Ok(ev) = res {
                        let fallback = pending_snap.as_ref().map(|s| s.id.clone());
                        ctx.record_incoming_transcript(ev, fallback);
                    }
                }
                _ = ctx.manual_trigger.notified() => {}
                _ = ctx.voice_trigger.notified() => {}
                _ = ctx.resume_notify.notified() => {}
            }
            continue;
        };

        // Yield cleanly when foreground interactive chat is streaming so background sight
        // never competes for local GPU resources.
        if ctx.analyzer.should_yield() {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                res = settled_rx.changed() => {
                    if res.is_ok() {
                        if let Some(latest) = settled_rx.borrow_and_update().clone() {
                            ctx.record_settled_seq(latest.seq);
                            pending_snap = Some(latest);
                        }
                    } else {
                        break;
                    }
                }
                res = transcript_rx.recv() => {
                    if let Ok(ev) = res {
                        let fallback = pending_snap.as_ref().map(|s| s.id.clone());
                        ctx.record_incoming_transcript(ev, fallback);
                    }
                }
                _ = tokio::time::sleep(YIELD_POLL_INTERVAL) => {}
            }
            continue;
        }

        let image_bytes = match tokio::fs::read(&snap.path).await {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Ok(_) | Err(_) => {
                // Evicted or missing on disk: skip stale snapshot and move on to newer frames.
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
                last_analyzed_voice_seq = last_analyzed_voice_seq.max(current_voice_seq);
                if pending_snap.as_ref().is_some_and(|p| p.seq == snap.seq) {
                    pending_snap = None;
                }
                continue;
            }
        };

        // Tier-0 ANE Vision OCR (<80ms, 0% Metal GPU) runs BEFORE Tier-1 VLM on ALL engines.
        let ocr_text = ctx.analyzer.extract_ocr(image_bytes.clone()).await;
        if let Some(ref ocr) = ocr_text {
            ctx.sensory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record_ocr(snap.id.clone(), ocr.clone());
        }

        // Semantic gating: if visual change is minor AND on-device OCR confirms the visible text
        // is >95% unchanged (and neither forced nor woken by a new voice question), skip Tier-1 VLM!
        if !forced
            && !has_new_voice
            && last_analyzed > 0
            && should_skip_vlm_semantic(
                snap.change_score,
                snap.tile_max_delta,
                last_vlm_ocr.as_deref(),
                ocr_text.as_deref(),
            )
        {
            ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
            let is_paused_now = ctx.paused_flag.load(Ordering::SeqCst);
            let is_enabled_now = ctx.enabled_flag.load(Ordering::SeqCst);
            let has_newer_pending = pending_snap.as_ref().is_some_and(|p| p.seq > snap.seq);
            ctx.update_state(|st| {
                st.vlm_skipped_semantic = st.vlm_skipped_semantic.saturating_add(1);
                st.last_analyzed_seq = st.last_analyzed_seq.max(snap.seq);
                st.latest_settled_seq = st.latest_settled_seq.max(snap.seq);
                st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
                if ocr_text.is_some() {
                    st.last_ocr_text = ocr_text.clone();
                }
                st.status = if !is_enabled_now {
                    SightStatus::Idle
                } else if is_paused_now {
                    SightStatus::Paused
                } else if st.lag_frames == 0 && !has_newer_pending {
                    SightStatus::CaughtUp
                } else {
                    SightStatus::Analyzing
                };
            });
            if !has_newer_pending {
                pending_snap = None;
            }
            continue;
        }

        let (timeline_snapshot, utterances_snapshot) = {
            let mut guard = ctx.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.status = SightStatus::Analyzing;
            if snap.seq > guard.latest_settled_seq {
                guard.latest_settled_seq = snap.seq;
            }
            guard.lag_frames = guard
                .latest_settled_seq
                .saturating_sub(guard.last_analyzed_seq);
            guard.error = None;
            if ocr_text.is_some() {
                guard.last_ocr_text = ocr_text.clone();
            }
            guard.vlm_calls = guard.vlm_calls.saturating_add(1);
            let tl = guard.timeline.clone();
            let utts = ctx
                .sensory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recent_utterances(6);
            let snapshot_state = guard.clone();
            drop(guard);
            ctx.emit(snapshot_state);
            (tl, utts)
        };

        let req = SightAnalysisRequest {
            snapshot: snap.clone(),
            image_bytes,
            timeline: timeline_snapshot,
            ocr_text: ocr_text.clone(),
            recent_utterances: utterances_snapshot,
            language: ctx.analyzer.learner_language(),
        };

        let cancel = CancelToken::new();
        let started = Instant::now();
        let mut fut = ctx.analyzer.analyze(req, cancel.clone());
        let mut preempted_by: Option<CastSnapshot> = None;
        let mut stopped = false;

        let outcome: Option<Result<SightAnalysisOutput, SightAnalyzeError>> = loop {
            tokio::select! {
                biased;
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        cancel.cancel();
                        let _ = tokio::time::timeout(PREEMPT_GRACE, &mut fut).await;
                        stopped = true;
                        break None;
                    }
                }
                res = &mut fut => {
                    break Some(res);
                }
                _ = ctx.resume_notify.notified() => {
                    if !ctx.enabled_flag.load(Ordering::SeqCst)
                        || (ctx.paused_flag.load(Ordering::SeqCst) && !forced)
                    {
                        cancel.cancel();
                        let _ = tokio::time::timeout(PREEMPT_GRACE, &mut fut).await;
                        break None;
                    }
                }
                changed = settled_rx.changed() => {
                    match changed {
                        Ok(()) => {
                            let maybe_newer = { settled_rx.borrow_and_update().clone() };
                            if let Some(newer) = maybe_newer {
                                ctx.record_settled_seq(newer.seq);
                                if newer.seq > snap.seq {
                                    pending_snap = Some(newer.clone());
                                    if newer.change_score >= MAJOR_SCENE_JUMP_BITS {
                                        tracing::debug!(
                                            old_seq = snap.seq,
                                            new_seq = newer.seq,
                                            change_score = newer.change_score,
                                            "preempting stale cast sight analysis on major scene jump"
                                        );
                                        cancel.cancel();
                                        let _ = tokio::time::timeout(PREEMPT_GRACE, &mut fut).await;
                                        preempted_by = Some(newer);
                                        break None;
                                    }
                                }
                            } else {
                                // Snapshots were cleared mid-analysis.
                                cancel.cancel();
                                let _ = tokio::time::timeout(PREEMPT_GRACE, &mut fut).await;
                                pending_snap = None;
                                ctx.last_attempted_seq.store(0, Ordering::SeqCst);
                                break None;
                            }
                        }
                        Err(_) => {
                            cancel.cancel();
                            stopped = true;
                            break None;
                        }
                    }
                }
            }
        };

        if stopped {
            break;
        }

        if let Some(newer) = preempted_by {
            pending_snap = Some(newer);
            continue;
        }

        let Some(res) = outcome else {
            continue;
        };

        // Pick up any frame that settled right as the analysis finished.
        if settled_rx.has_changed().unwrap_or(false) {
            if let Some(latest) = settled_rx.borrow_and_update().clone() {
                if latest.seq > snap.seq {
                    pending_snap = Some(latest);
                }
            }
        }

        match res {
            Ok(output) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let analyzed_at = now_secs();
                last_vlm_ocr = ocr_text.clone();
                last_analyzed_voice_seq = last_analyzed_voice_seq.max(current_voice_seq);
                let beat = SightBeat {
                    seq: snap.seq,
                    snapshot_id: Some(snap.id.clone()),
                    captured_at: snap.captured_at,
                    observation: output.observation.clone(),
                    verdict: output.verdict,
                };
                ctx.sensory
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_beat(beat.clone());
                let feedback = SightFeedback {
                    snapshot_id: snap.id.clone(),
                    seq: snap.seq,
                    captured_at: snap.captured_at,
                    analyzed_at,
                    device_name: snap.device_name.clone(),
                    verdict: output.verdict,
                    headline: output.headline,
                    feedback: output.feedback,
                    observation: output.observation,
                    suggested_prompt: output.suggested_prompt,
                    topic: output.topic,
                    wrong_belief: output.misconception.as_ref().map(|m| m.wrong_belief.clone()),
                };
                if let Some(note) = output.misconception {
                    let key = (note.topic.to_lowercase(), note.concept.to_lowercase());
                    if !saved_misconceptions.contains(&key) {
                        match ctx.analyzer.persist_misconception(&note) {
                            Ok(()) => {
                                saved_misconceptions.insert(key);
                                ctx.sensory
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .push_misconception(snap.captured_at, note);
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to save cast misconception");
                            }
                        }
                    }
                }
                ctx.sensory
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .session
                    .log_note(feedback.clone());
                if ctx.enabled_flag.load(Ordering::SeqCst) {
                    ctx.receiver.publish_coach_cue(Some(CoachCue {
                        seq: feedback.seq,
                        verdict: feedback.verdict,
                        headline: feedback.headline.clone(),
                        feedback: feedback.feedback.clone(),
                    }));
                }
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
                let is_paused_now = ctx.paused_flag.load(Ordering::SeqCst);
                let is_enabled_now = ctx.enabled_flag.load(Ordering::SeqCst);
                let has_newer_pending = pending_snap.as_ref().is_some_and(|p| p.seq > snap.seq);

                ctx.update_state(|st| {
                    st.last_analyzed_seq = st.last_analyzed_seq.max(snap.seq);
                    st.latest_settled_seq = st.latest_settled_seq.max(snap.seq);
                    if let Some(ref p) = pending_snap {
                        st.latest_settled_seq = st.latest_settled_seq.max(p.seq);
                    }
                    st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
                    st.last_analyzed_at = Some(analyzed_at);
                    st.last_latency_ms = Some(elapsed_ms);
                    st.current_feedback = Some(feedback);
                    if st.timeline.last().is_some_and(|b| b.seq == beat.seq) {
                        if let Some(last) = st.timeline.last_mut() {
                            *last = beat;
                        }
                    } else {
                        st.timeline.push(beat);
                        while st.timeline.len() > MAX_TIMELINE_BEATS {
                            st.timeline.remove(0);
                        }
                    }
                    st.error = None;
                    st.status = if !is_enabled_now {
                        SightStatus::Idle
                    } else if is_paused_now {
                        SightStatus::Paused
                    } else if st.lag_frames == 0 && !has_newer_pending {
                        SightStatus::CaughtUp
                    } else {
                        SightStatus::Analyzing
                    };
                });

                if !has_newer_pending {
                    pending_snap = None;
                }
            }
            Err(SightAnalyzeError::Cancelled) => {
                // Preempted, paused or yielded to a tutor turn: a manual look still happens after.
                if forced && ctx.analyzer.should_yield() {
                    ctx.force_analyze.store(true, Ordering::SeqCst);
                }
            }
            Err(SightAnalyzeError::BackendBusy) => {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(BUSY_RETRY_DELAY) => {}
                }
            }
            Err(SightAnalyzeError::OfflineUnavailable(msg)) => {
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
                // A failed voice-triggered analysis must not re-fire until a newer utterance.
                last_analyzed_voice_seq = last_analyzed_voice_seq.max(current_voice_seq);
                ctx.update_state(|st| {
                    st.status = SightStatus::OfflineUnavailable;
                    st.error = Some(msg);
                    st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
                });
            }
            Err(SightAnalyzeError::Failed(msg)) => {
                tracing::warn!(seq = snap.seq, error = %msg, "Teacher Sight analysis failed");
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
                // A failed voice-triggered analysis must not re-fire until a newer utterance.
                last_analyzed_voice_seq = last_analyzed_voice_seq.max(current_voice_seq); // failed-analysis guard
                ctx.update_state(|st| {
                    st.status = SightStatus::Error;
                    st.error = Some(msg);
                    st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
                });
            }
        }
    }
}

/* ---------------- Prompting & Structured/Prose Parsing ---------------- */

pub fn build_sight_system_prompt(language: &str) -> String {
    let lang = if language.trim().is_empty() {
        "English"
    } else {
        language.trim()
    };
    format!(
        "You are Didactum's live Teacher Sight coach quietly watching the learner's cast screen.\n\
         Respond ONLY with a single compact JSON object (no markdown fences, no extra prose) using these exact keys:\n\
         {{\"verdict\":\"on_track|nudge|misconception|milestone|observing\",\"headline\":\"<=12 words\",\"feedback\":\"2-3 crisp encouraging teacher sentences directly addressing what is on screen right now\",\"observation\":\"1 short factual sentence for rolling memory\",\"suggestedPrompt\":\"1 short follow-up question the learner can tap\",\"topic\":\"short subject/topic or null\"}}\n\
         Only when the screen shows a genuine wrong belief (verdict misconception), also include \"concept\":\"2-5 words\", \"wrongBelief\":\"the mistaken idea, 1 sentence\" and \"correction\":\"what is true instead, 1 sentence\".\n\
         Write every value except verdict in {lang}.\n\
         Be warm, concrete, and specific to the visible work on screen. Never invent unseen content."
    )
}

pub fn build_sight_user_prompt(req: &SightAnalysisRequest, ocr_text: Option<&str>) -> String {
    let mut out = String::new();
    if !req.timeline.is_empty() {
        out.push_str("Recent observations (oldest to newest):\n");
        for beat in &req.timeline {
            out.push_str(&format!("- #{}: {}\n", beat.seq, beat.observation));
        }
        out.push('\n');
    }
    if !req.recent_utterances.is_empty() {
        let non_empty: Vec<&AudioUtterance> = req
            .recent_utterances
            .iter()
            .filter(|u| !u.text.trim().is_empty())
            .collect();
        if !non_empty.is_empty() {
            out.push_str("Recent spoken thoughts from learner (Voice Think-Aloud):\n");
            for utt in non_empty {
                match &utt.linked_snapshot_id {
                    Some(snap_id) => out.push_str(&format!(
                        "- [{} · screen {}] \"{}\"\n",
                        utt.source, snap_id, utt.text
                    )),
                    None => out.push_str(&format!("- [{}] \"{}\"\n", utt.source, utt.text)),
                }
            }
            out.push('\n');
        }
    }
    out.push_str(&format!(
        "Latest settled frame #{} from \"{}\" (change score {}).",
        req.snapshot.seq, req.snapshot.device_name, req.snapshot.change_score
    ));
    let effective_ocr = ocr_text.or(req.ocr_text.as_deref());
    if let Some(ocr) = effective_ocr.map(str::trim).filter(|s| !s.is_empty()) {
        let clipped: String = ocr.chars().take(1800).collect();
        out.push_str("\n\nVisible text extracted on-device via OCR:\n");
        out.push_str(&clipped);
    }
    out.push_str("\n\nReturn the JSON coaching update for this latest screen.");
    out
}

/// Parses a model response into [`SightAnalysisOutput`], stripping `<think>` tags and code
/// fences first, and gracefully falling back to plain prose if a small model skips JSON.
pub fn parse_sight_analysis_output(raw: &str) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    let cleaned = strip_think_blocks(raw);
    let trimmed = strip_code_fence(&cleaned);
    if trimmed.is_empty() {
        return Err(SightAnalyzeError::Failed(
            "empty response from sight analyzer".to_string(),
        ));
    }

    if let Some(val) = extract_json_object(raw) {
        let verdict = val
            .get("verdict")
            .and_then(Value::as_str)
            .map(SightVerdict::parse)
            .unwrap_or(SightVerdict::Observing);

        let feedback = pick_str(&val, &["feedback", "message", "coaching", "advice"])
            .unwrap_or_default();
        let raw_headline = pick_str(&val, &["headline", "title", "summary"]).unwrap_or_default();
        let raw_observation =
            pick_str(&val, &["observation", "note", "seen"]).unwrap_or_default();
        let suggested_prompt = pick_str(
            &val,
            &["suggestedPrompt", "suggested_prompt", "followUp", "prompt"],
        );
        let topic = pick_str(&val, &["topic", "subject"])
            .filter(|t| !t.eq_ignore_ascii_case("null"));

        let final_feedback = if !feedback.is_empty() {
            feedback
        } else if !raw_headline.is_empty() {
            raw_headline.clone()
        } else if !raw_observation.is_empty() {
            raw_observation.clone()
        } else {
            return Err(SightAnalyzeError::Failed(
                "sight JSON contained no feedback text".to_string(),
            ));
        };

        let final_headline = cap_words(
            if !raw_headline.is_empty() {
                &raw_headline
            } else {
                first_sentence(&final_feedback)
            },
            12,
        );
        let final_observation = if !raw_observation.is_empty() {
            raw_observation
        } else {
            first_sentence(&final_feedback).to_string()
        };

        let misconception = (verdict == SightVerdict::Misconception)
            .then(|| {
                let concept = pick_str(&val, &["concept"]).or_else(|| topic.clone())?;
                Some(MisconceptionNote {
                    topic: topic.clone().unwrap_or_else(|| concept.clone()),
                    concept,
                    wrong_belief: pick_str(&val, &["wrongBelief", "wrong_belief"])?,
                    correction: pick_str(&val, &["correction"])?,
                })
            })
            .flatten();

        return Ok(SightAnalysisOutput {
            verdict,
            headline: final_headline,
            feedback: final_feedback,
            observation: final_observation,
            suggested_prompt,
            topic,
            misconception,
        });
    }

    // Clean plain-text prose fallback for smaller models that omit JSON framing.
    let collapsed = collapse_whitespace(trimmed);
    if collapsed.is_empty() {
        return Err(SightAnalyzeError::Failed(
            "empty prose response from sight analyzer".to_string(),
        ));
    }
    let first = first_sentence(&collapsed);
    let headline = cap_words(first, 12);
    let observation = cap_words(first, 24);
    let feedback = take_sentences(&collapsed, 3).to_string();

    Ok(SightAnalysisOutput {
        verdict: SightVerdict::Observing,
        headline,
        feedback,
        observation,
        suggested_prompt: None,
        topic: None,
        misconception: None,
    })
}

fn pick_str(val: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = val.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn cap_words(text: &str, max_words: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= max_words {
        words.join(" ")
    } else {
        format!("{}…", words[..max_words].join(" ").trim_end_matches(['.', ',', ';', ':']))
    }
}

/* ---------------- Production AppSightAnalyzer ---------------- */

/// Production multimodal sight analyzer backed by the active configured Didactum engine:
/// - Prefers the local engine's direct vision (`max_tokens: 220`, `temperature: 0.2`, `enable_thinking: false`)
///   when the local engine is selected or in Strict Offline Mode.
/// - Runs active CLI (`claude` or `agy`) at `low` effort under full Kiosk Seatbelt when selected
///   and online.
pub struct AppSightAnalyzer {
    state: Weak<AppState>,
}

impl AppSightAnalyzer {
    pub fn new(state: Weak<AppState>) -> Self {
        Self { state }
    }
}

impl SightAnalyzer for AppSightAnalyzer {
    fn persist_misconception(&self, note: &MisconceptionNote) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        crate::cast_lesson::save_misconception(&state, note)
    }

    fn persist_recap(&self, recap: &CastRecap) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("app is shutting down".to_string());
        };
        crate::cast_lesson::save_recap(&state, recap)
    }

    fn persist_recap_to_profile(
        &self,
        db: &db::DidactumDb,
        blobs: &Arc<content::BlobStore>,
        recap: &CastRecap,
    ) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("app is shutting down".to_string());
        };
        crate::cast_lesson::save_recap_to_profile(&state, db, blobs, recap)
    }

    fn should_yield(&self) -> bool {
        self.state
            .upgrade()
            .is_some_and(|st| st.is_generating())
    }

    fn learner_language(&self) -> String {
        self.state
            .upgrade()
            .map(|st| crate::tutor_host::load_learner_profile(&st.db()).language)
            .filter(|lang| !lang.trim().is_empty())
            .unwrap_or_else(|| "English".to_string())
    }

    fn analyze<'a>(
        &'a self,
        req: SightAnalysisRequest,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>> {
        Box::pin(async move {
            let Some(state) = self.state.upgrade() else {
                return Err(SightAnalyzeError::Cancelled);
            };
            let settings = state
                .get_settings()
                .map_err(|e| SightAnalyzeError::Failed(e.to_string()))?;
            let backend = crate::commands::resolve_engine_backend(
                &state,
                &settings,
                crate::commands::EngineSurface::Sight,
            )
            .await
            .map_err(|e| SightAnalyzeError::OfflineUnavailable(e.message))?;
            match backend {
                crate::commands::EngineBackend::LocalEngine {
                    base_url,
                    api_key,
                    model,
                } => {
                    analyze_via_local_engine(base_url, api_key, model, req, cancel, YieldSignal::tutor_turns(&state))
                        .await
                }
                crate::commands::EngineBackend::Custom {
                    base_url,
                    api_key,
                    model,
                } => {
                    analyze_via_custom(base_url, api_key, model, req, cancel).await
                }
                crate::commands::EngineBackend::Cli(mut cfg) => {
                    cfg.effort = "low".to_string();
                    analyze_via_cli(&state, cfg, req, cancel).await
                }
            }
        })
    }
}

fn has_non_visual_sight_context(req: &SightAnalysisRequest) -> bool {
    req.ocr_text.as_deref().is_some_and(|s| !s.trim().is_empty())
        || req
            .recent_utterances
            .iter()
            .any(|u| !u.text.trim().is_empty())
}

fn text_only_no_ocr_fallback_output() -> SightAnalysisOutput {
    SightAnalysisOutput {
        verdict: SightVerdict::Observing,
        headline: "Watching screen via on-device OCR".to_string(),
        feedback: "Teacher Sight is currently reading visible text and your voice questions. Show text or equations on screen, or switch to a local vision model for image-only diagrams.".to_string(),
        observation: "Screen visible without readable OCR text while using text-only AI.".to_string(),
        suggested_prompt: None,
        topic: None,
        misconception: None,
    }
}

pub(crate) async fn analyze_via_local_engine(
    base_url: String,
    api_key: String,
    model: String,
    req: SightAnalysisRequest,
    cancel: CancelToken,
    mut signal: YieldSignal,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }

    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, req.ocr_text.as_deref());

    let endpoint = Endpoint { base_url: base_url.clone(), api_key, model: model.clone() };
    let job = Job {
        affinity_key: "didactum-cast-sight",
        max_tokens: SIGHT_MAX_TOKENS,
        temperature: SIGHT_TEMPERATURE,
    };

    let known_text_only = tutor::is_known_text_only_endpoint(&base_url, &model);
    if !known_text_only {
        let raw_bytes = req.image_bytes.clone();
        let mime = req.snapshot.mime_type.clone();
        let data_uri = tokio::task::spawn_blocking(move || {
            let (out_mime, bytes) =
                if mime == "image/jpeg" && raw_bytes.len() <= SIGHT_IMAGE_RECOMPRESS_THRESHOLD {
                    ("image/jpeg".to_string(), raw_bytes)
                } else {
                    match tutor::normalize_image_to_jpeg(&raw_bytes, SIGHT_IMAGE_MAX_DIM) {
                        Ok(norm) => ("image/jpeg".to_string(), norm),
                        Err(_) => (mime, raw_bytes),
                    }
                };
            tutor::data_uri(&out_mime, &bytes)
        })
        .await
        .map_err(|e| SightAnalyzeError::Failed(format!("image prep failed: {e}")))?;

        if cancel.is_cancelled() {
            return Err(SightAnalyzeError::Cancelled);
        }

        let multimodal_messages = vec![
            ChatCompletionMessage::system(system.clone()),
            ChatCompletionMessage::user_multimodal(user.clone(), &[data_uri]),
        ];

        match background::complete(&endpoint, job, &multimodal_messages, &mut signal, &cancel).await {
            Ok(reply) => return parse_sight_analysis_output(&reply),
            Err(TutorError::Cancelled) => return Err(SightAnalyzeError::Cancelled),
            Err(err) if tutor::is_image_rejection_http_400(&err) => {
                tracing::warn!(
                    model = %model,
                    error = %err,
                    "the model server rejected the Cast Sight image with HTTP 400; switching Sight to OCR text-only fallback"
                );
                tutor::mark_text_only_endpoint(&base_url, &model);
            }
            Err(other) => return Err(SightAnalyzeError::Failed(other.to_string())),
        }
    }

    if !has_non_visual_sight_context(&req) {
        return Ok(text_only_no_ocr_fallback_output());
    }

    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }

    let text_only_messages = vec![
        ChatCompletionMessage::system(system),
        ChatCompletionMessage::user_text(user),
    ];
    let reply = background::complete(&endpoint, job, &text_only_messages, &mut signal, &cancel)
        .await
        .map_err(|err| match err {
            TutorError::Cancelled => SightAnalyzeError::Cancelled,
            other => SightAnalyzeError::Failed(other.to_string()),
        })?;

    parse_sight_analysis_output(&reply)
}

async fn analyze_via_custom(
    base_url: String,
    api_key: String,
    model: String,
    req: SightAnalysisRequest,
    cancel: CancelToken,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }
    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, req.ocr_text.as_deref());
    let mut cfg = tutor::InklingClientConfig::new(&base_url, &api_key, &model)
        .generic_openai()
        .with_thinking(false);
    cfg.max_tokens = SIGHT_MAX_TOKENS;
    cfg.temperature = SIGHT_TEMPERATURE;
    let client = tutor::InklingClient::new(cfg);

    if !tutor::is_known_text_only_endpoint(&base_url, &model) {
        let raw_bytes = req.image_bytes.clone();
        let mime = req.snapshot.mime_type.clone();
        let data_uri = tokio::task::spawn_blocking(move || {
            let (out_mime, bytes) =
                if mime == "image/jpeg" && raw_bytes.len() <= SIGHT_IMAGE_RECOMPRESS_THRESHOLD {
                    ("image/jpeg".to_string(), raw_bytes)
                } else {
                    match tutor::normalize_image_to_jpeg(&raw_bytes, SIGHT_IMAGE_MAX_DIM) {
                        Ok(norm) => ("image/jpeg".to_string(), norm),
                        Err(_) => (mime, raw_bytes),
                    }
                };
            tutor::data_uri(&out_mime, &bytes)
        })
        .await
        .map_err(|e| SightAnalyzeError::Failed(format!("image prep failed: {e}")))?;

        let multimodal = vec![
            ChatCompletionMessage::system(system.clone()),
            ChatCompletionMessage::user_multimodal(user.clone(), &[data_uri]),
        ];
        match client.stream_chat_completion(&multimodal, &[], &cancel, |_| {}).await {
            Ok(reply) => return parse_sight_analysis_output(&reply.content),
            Err(TutorError::Cancelled) => return Err(SightAnalyzeError::Cancelled),
            Err(err) if tutor::is_image_rejection_http_400(&err) => {
                tutor::mark_text_only_endpoint(&base_url, &model);
            }
            Err(other) => return Err(SightAnalyzeError::Failed(other.to_string())),
        }
    }

    if !has_non_visual_sight_context(&req) {
        return Ok(text_only_no_ocr_fallback_output());
    }
    let text_only = vec![
        ChatCompletionMessage::system(system),
        ChatCompletionMessage::user_text(user),
    ];
    let reply = client
        .stream_chat_completion(&text_only, &[], &cancel, |_| {})
        .await
        .map_err(|err| match err {
            TutorError::Cancelled => SightAnalyzeError::Cancelled,
            other => SightAnalyzeError::Failed(other.to_string()),
        })?;
    parse_sight_analysis_output(&reply.content)
}

async fn analyze_via_cli(
    state: &Arc<AppState>,
    cfg: crate::commands::CliTurnConfig,
    req: SightAnalysisRequest,
    cancel: CancelToken,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }
    if !has_non_visual_sight_context(&req) {
        return Ok(text_only_no_ocr_fallback_output());
    }
    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, req.ocr_text.as_deref());
    let text = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&text);
    crate::commands::run_cli_provider_turn(
        state,
        cfg,
        format!("{system}\n\n"),
        user,
        Vec::new(),
        cancel,
        Box::new(move |ev| {
            if let tutor::ExternalDelta::Text(t) = ev {
                sink.lock().unwrap_or_else(PoisonError::into_inner).push_str(&t);
            }
        }),
    )
    .await
    .map_err(|err| match err {
        TutorError::Cancelled => SightAnalyzeError::Cancelled,
        other => SightAnalyzeError::Failed(other.to_string()),
    })?;
    let text = text.lock().unwrap_or_else(PoisonError::into_inner).clone();
    parse_sight_analysis_output(&text)
}

#[cfg(test)]
mod local_engine_fallback_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn analyze_via_local_engine_recovers_from_cluster_text_only_http_400_and_caches_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let total_hits = Arc::new(AtomicUsize::new(0));
        let hits_for_srv = Arc::clone(&total_hits);

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                hits_for_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 32 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let is_multimodal = req_text.contains("\"image_url\"");
                if is_multimodal {
                    let body = r#"{"error":{"message":"Image, video and audio input are not supported while this model runs on a cluster. The cluster serves its text model only.","type":"invalid_request_error","param":"messages","code":null}}"#;
                    let resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"verdict\\\":\\\"on_track\\\",\\\"headline\\\":\\\"Great setup\\\",\\\"feedback\\\":\\\"Your quadratic setup looks clean.\\\",\\\"observation\\\":\\\"Solving x^2 - 4 = 0.\\\",\\\"suggestedPrompt\\\":\\\"What are both roots?\\\",\\\"topic\\\":\\\"Algebra\\\"}\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let base_url = format!("http://{addr}");
        let model = format!("qwen4-cluster-test-{}", addr.port());
        let make_req = |ocr: Option<&str>| SightAnalysisRequest {
            snapshot: CastSnapshot {
                id: "snap-1".into(),
                seq: 1,
                captured_at: 1_700_000_000,
                device_name: "AirPlay Screen".into(),
                mime_type: "image/jpeg".into(),
                width: Some(498),
                height: Some(1080),
                size_bytes: 4,
                dhash: 0,
                change_score: 40,
                tile_max_delta: 80,
                ocr_text: None,
                path: "/tmp/unused.jpg".into(),
            },
            image_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
            ocr_text: ocr.map(str::to_string),
            timeline: Vec::new(),
            recent_utterances: Vec::new(),
            language: "English".into(),
        };

        // Call 1: multimodal -> 400 -> automatic text-only retry using ANE OCR -> succeeds!
        let out1 = analyze_via_local_engine(
            base_url.clone(),
            String::new(),
            model.clone(),
            make_req(Some("Solve x^2 - 4 = 0")),
            CancelToken::new(),
            YieldSignal::never(),
        )
        .await
        .expect("cluster HTTP 400 must recover via OCR text-only fallback");
        assert_eq!(out1.verdict, SightVerdict::OnTrack);
        assert_eq!(out1.headline, "Great setup");
        assert_eq!(total_hits.load(Ordering::SeqCst), 2);

        // Call 2: endpoint is now cached text-only -> skips multimodal (only 1 hit!).
        let out2 = analyze_via_local_engine(
            base_url.clone(),
            String::new(),
            model.clone(),
            make_req(Some("x = 2 or x = -2")),
            CancelToken::new(),
            YieldSignal::never(),
        )
        .await
        .expect("cached text-only sight call must succeed directly");
        assert_eq!(out2.verdict, SightVerdict::OnTrack);
        assert_eq!(total_hits.load(Ordering::SeqCst), 3);

        // Call 3: text-only endpoint with empty OCR returns a non-error Observing fallback (0 extra hits).
        let out3 = analyze_via_local_engine(base_url, String::new(), model, make_req(None), CancelToken::new(), YieldSignal::never())
            .await
            .expect("empty OCR on text-only model must not pause Sight on error");
        assert_eq!(out3.verdict, SightVerdict::Observing);
        assert_eq!(total_hits.load(Ordering::SeqCst), 3);

        srv.abort();
    }

    #[tokio::test]
    async fn recap_recorder_take_and_save_recap_now_run_off_mutexes_and_tokio_worker() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-recap-offload-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
        let jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        receiver
            .ingest_frame("Test iPad", Some("image/jpeg"), jpeg)
            .expect("ingest");

        let engine = Arc::new(CastSightEngine::new(Arc::clone(&receiver), tx));
        let caller_thread = std::thread::current().id();
        let saved_done = Arc::new(Notify::new());
        let saved_count = Arc::new(AtomicUsize::new(0));

        struct ProbeAnalyzer {
            engine: Weak<CastSightEngine>,
            receiver: Arc<CastReceiver>,
            caller_thread: std::thread::ThreadId,
            done: Arc<Notify>,
            count: Arc<AtomicUsize>,
        }

        impl SightAnalyzer for ProbeAnalyzer {
            fn analyze<'a>(
                &'a self,
                _req: SightAnalysisRequest,
                _cancel: CancelToken,
            ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>> {
                Box::pin(async { Err(SightAnalyzeError::Cancelled) })
            }

            fn persist_recap(&self, recap: &CastRecap) -> Result<(), String> {
                assert_ne!(
                    std::thread::current().id(),
                    self.caller_thread,
                    "save_recap_now must persist off the Tokio worker thread"
                );
                let eng = self.engine.upgrade().expect("engine alive");
                assert!(
                    eng.recorder.recapped.try_lock().is_ok(),
                    "recapped mutex must not be held during persist_recap"
                );
                assert!(
                    eng.sensory.try_lock().is_ok(),
                    "sensory mutex must not be held during persist_recap"
                );
                assert_eq!(self.receiver.list_snapshots().len(), 1);
                assert_eq!(recap.snapshots.len(), 1);
                self.count.fetch_add(1, Ordering::SeqCst);
                self.done.notify_one();
                Ok(())
            }
        }

        let probe = Arc::new(ProbeAnalyzer {
            engine: Arc::downgrade(&engine),
            receiver: Arc::clone(&receiver),
            caller_thread,
            done: Arc::clone(&saved_done),
            count: Arc::clone(&saved_count),
        });
        *engine.analyzer.lock().unwrap_or_else(PoisonError::into_inner) = Some(probe);

        engine.save_recap_now();
        tokio::time::timeout(Duration::from_secs(2), saved_done.notified())
            .await
            .expect("save_recap_now must complete off-thread");
        assert_eq!(saved_count.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
