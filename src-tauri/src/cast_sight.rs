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
//! - Honors Strict Offline Mode (never spawns cloud CLIs when offline; uses local oMLX seamlessly).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, watch, Notify};
use tokio::task::JoinHandle;
use tutor::{CancelToken, ChatCompletionMessage, InklingClient, InklingClientConfig, TutorError};

use crate::cast::{CastReceiver, CastSnapshot, MAJOR_SCENE_JUMP_BITS};
use crate::state::{AppEvent, AppState};

pub const EVENT_CAST_SIGHT_UPDATE: &str = "didactum:cast-sight-update";
pub const MAX_TIMELINE_BEATS: usize = 8;
pub const SIGHT_MAX_TOKENS: u32 = 220;
pub const SIGHT_TEMPERATURE: f32 = 0.2;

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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SightBeat {
    pub seq: u64,
    pub captured_at: i64,
    pub observation: String,
    pub verdict: SightVerdict,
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
            error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SightAnalysisRequest {
    pub snapshot: CastSnapshot,
    pub image_bytes: Vec<u8>,
    pub timeline: Vec<SightBeat>,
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

    /// Preferred language of the active learner (e.g. `"English"`, `"Spanish"`, `"ja"`).
    fn learner_language(&self) -> String {
        "English".to_string()
    }
}

struct SightRuntime {
    stop_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct CastSightEngine {
    state: Arc<Mutex<CastSightState>>,
    event_tx: broadcast::Sender<AppEvent>,
    receiver: Arc<CastReceiver>,
    runtime: tokio::sync::Mutex<Option<SightRuntime>>,
    manual_trigger: Arc<Notify>,
    resume_notify: Arc<Notify>,
    force_analyze: Arc<AtomicBool>,
    last_attempted_seq: Arc<AtomicU64>,
    paused_flag: Arc<AtomicBool>,
    enabled_flag: Arc<AtomicBool>,
}

impl CastSightEngine {
    pub fn new(receiver: Arc<CastReceiver>, event_tx: broadcast::Sender<AppEvent>) -> Self {
        let initial_enabled = receiver.status().sight_enabled;
        Self {
            state: Arc::new(Mutex::new(CastSightState {
                enabled: initial_enabled,
                ..CastSightState::default()
            })),
            event_tx,
            receiver,
            runtime: tokio::sync::Mutex::new(None),
            manual_trigger: Arc::new(Notify::new()),
            resume_notify: Arc::new(Notify::new()),
            force_analyze: Arc::new(AtomicBool::new(false)),
            last_attempted_seq: Arc::new(AtomicU64::new(0)),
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

        let (stop_tx, stop_rx) = watch::channel(false);
        let settled_rx = self.receiver.subscribe_settled();
        let ctx = WorkerCtx {
            state: Arc::clone(&self.state),
            event_tx: self.event_tx.clone(),
            receiver: Arc::clone(&self.receiver),
            analyzer,
            manual_trigger: Arc::clone(&self.manual_trigger),
            resume_notify: Arc::clone(&self.resume_notify),
            force_analyze: Arc::clone(&self.force_analyze),
            last_attempted_seq: Arc::clone(&self.last_attempted_seq),
            paused_flag: Arc::clone(&self.paused_flag),
            enabled_flag: Arc::clone(&self.enabled_flag),
        };
        let task = tokio::spawn(async move {
            run_sight_worker(ctx, settled_rx, stop_rx).await;
        });

        *rt_guard = Some(SightRuntime { stop_tx, task });
        next_status
    }

    /// Stops the background sight worker cleanly and transitions status to `idle`.
    pub async fn stop(&self) -> CastSightState {
        let runtime = {
            let mut rt_guard = self.runtime.lock().await;
            rt_guard.take()
        };
        if let Some(rt) = runtime {
            let _ = rt.stop_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), rt.task).await;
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
        self.emit_state(next.clone());
        next
    }

    /// Clears all proactive sight feedback, rolling observations, errors, and sequence counters.
    pub fn clear(&self) -> CastSightState {
        self.last_attempted_seq.store(0, Ordering::SeqCst);
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.last_analyzed_seq = 0;
            guard.latest_settled_seq = 0;
            guard.lag_frames = 0;
            guard.last_analyzed_at = None;
            guard.last_latency_ms = None;
            guard.current_feedback = None;
            guard.timeline.clear();
            guard.error = None;
            if guard.status != SightStatus::Idle && guard.status != SightStatus::Paused {
                guard.status = SightStatus::Watching;
            }
            guard.clone()
        };
        self.emit_state(next.clone());
        next
    }

    /// Compact summary of recent proactive observations for enriching interactive tutor turns.
    pub fn rolling_context_summary(&self) -> Option<String> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.timeline.is_empty() && guard.current_feedback.is_none() {
            return None;
        }
        let mut lines = Vec::new();
        for beat in guard.timeline.iter().rev().take(4).rev() {
            lines.push(format!("- Frame #{}: {}", beat.seq, beat.observation));
        }
        if let Some(fb) = &guard.current_feedback {
            lines.push(format!("Latest coach note: {} — {}", fb.headline, fb.feedback));
        }
        Some(lines.join("\n"))
    }

    fn emit_state(&self, state: CastSightState) {
        let _ = self.event_tx.send(AppEvent::CastSightUpdate(state));
    }
}

struct WorkerCtx {
    state: Arc<Mutex<CastSightState>>,
    event_tx: broadcast::Sender<AppEvent>,
    receiver: Arc<CastReceiver>,
    analyzer: Arc<dyn SightAnalyzer>,
    manual_trigger: Arc<Notify>,
    resume_notify: Arc<Notify>,
    force_analyze: Arc<AtomicBool>,
    last_attempted_seq: Arc<AtomicU64>,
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
}

async fn run_sight_worker(
    ctx: WorkerCtx,
    mut settled_rx: watch::Receiver<Option<CastSnapshot>>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut pending_snap: Option<CastSnapshot> = settled_rx.borrow_and_update().clone();

    loop {
        if *stop_rx.borrow() {
            break;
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

        let target_snap = match (&pending_snap, enabled, paused, forced) {
            (Some(snap), true, false, true) => Some(snap.clone()),
            (Some(snap), true, true, true) => Some(snap.clone()),
            (Some(snap), true, false, false)
                if snap.seq > last_analyzed && snap.seq > last_attempted =>
            {
                Some(snap.clone())
            }
            _ => None,
        };

        let Some(snap) = target_snap else {
            // Wait reactively for a new settled frame, manual trigger, resume, or shutdown.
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
                                ctx.last_attempted_seq.store(0, Ordering::SeqCst);
                            }
                        }
                        Err(_) => break,
                    }
                }
                _ = ctx.manual_trigger.notified() => {}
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
                _ = tokio::time::sleep(YIELD_POLL_INTERVAL) => {}
            }
            continue;
        }

        let image_bytes = match tokio::fs::read(&snap.path).await {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Ok(_) | Err(_) => {
                // Evicted or missing on disk: skip stale snapshot and move on to newer frames.
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
                if pending_snap.as_ref().is_some_and(|p| p.seq == snap.seq) {
                    pending_snap = None;
                }
                continue;
            }
        };

        let timeline_snapshot = {
            let mut guard = ctx.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.status = SightStatus::Analyzing;
            if snap.seq > guard.latest_settled_seq {
                guard.latest_settled_seq = snap.seq;
            }
            guard.lag_frames = guard
                .latest_settled_seq
                .saturating_sub(guard.last_analyzed_seq);
            guard.error = None;
            let tl = guard.timeline.clone();
            let snapshot_state = guard.clone();
            drop(guard);
            ctx.emit(snapshot_state);
            tl
        };

        let req = SightAnalysisRequest {
            snapshot: snap.clone(),
            image_bytes,
            timeline: timeline_snapshot,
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
                let beat = SightBeat {
                    seq: snap.seq,
                    captured_at: snap.captured_at,
                    observation: output.observation.clone(),
                    verdict: output.verdict,
                };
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
                };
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
                // Cancelled cleanly (preempted or paused). Loop immediately.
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
                ctx.update_state(|st| {
                    st.status = SightStatus::OfflineUnavailable;
                    st.error = Some(msg);
                    st.lag_frames = st.latest_settled_seq.saturating_sub(st.last_analyzed_seq);
                });
            }
            Err(SightAnalyzeError::Failed(msg)) => {
                ctx.last_attempted_seq.fetch_max(snap.seq, Ordering::SeqCst);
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
         Write headline, feedback, observation, suggestedPrompt, and topic in {lang}.\n\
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
    out.push_str(&format!(
        "Latest settled frame #{} from \"{}\" (change score {}).",
        req.snapshot.seq, req.snapshot.device_name, req.snapshot.change_score
    ));
    if let Some(ocr) = ocr_text.map(str::trim).filter(|s| !s.is_empty()) {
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
    let trimmed = strip_code_fences(&cleaned);
    if trimmed.is_empty() {
        return Err(SightAnalyzeError::Failed(
            "empty response from sight analyzer".to_string(),
        ));
    }

    if let Some(val) = try_parse_json_object(&trimmed) {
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
        let topic = pick_str(&val, &["topic", "subject"]);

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

        return Ok(SightAnalysisOutput {
            verdict,
            headline: final_headline,
            feedback: final_feedback,
            observation: final_observation,
            suggested_prompt,
            topic,
        });
    }

    // Clean plain-text prose fallback for smaller models that omit JSON framing.
    let collapsed = collapse_whitespace(&trimmed);
    if collapsed.is_empty() {
        return Err(SightAnalyzeError::Failed(
            "empty prose response from sight analyzer".to_string(),
        ));
    }
    let first = first_sentence(&collapsed);
    let headline = cap_words(first, 12);
    let observation = cap_words(first, 24);
    let feedback = take_sentences(&collapsed, 3);

    Ok(SightAnalysisOutput {
        verdict: SightVerdict::Observing,
        headline,
        feedback,
        observation,
        suggested_prompt: None,
        topic: None,
    })
}

fn strip_think_blocks(raw: &str) -> String {
    let mut out = raw.to_string();
    while let Some(start) = out.find("<think>") {
        if let Some(end_rel) = out[start + 7..].find("</think>") {
            let end = start + 7 + end_rel + 8;
            out.replace_range(start..end, " ");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map(|idx| &rest[idx + 1..])
            .unwrap_or(rest);
        let body = after_lang
            .rfind("```")
            .map(|idx| &after_lang[..idx])
            .unwrap_or(after_lang);
        body.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn try_parse_json_object(text: &str) -> Option<Value> {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
        return Some(Value::Object(map));
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    match serde_json::from_str::<Value>(&text[start..=end]).ok()? {
        Value::Object(map) => Some(Value::Object(map)),
        _ => None,
    }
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

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_sentence(text: &str) -> &str {
    let trimmed = text.trim();
    for (idx, ch) in trimmed.char_indices() {
        if matches!(ch, '.' | '!' | '?' | '\n') {
            let candidate = trimmed[..=idx].trim();
            if candidate.len() >= 4 {
                return candidate;
            }
        }
    }
    trimmed
}

fn take_sentences(text: &str, max_sentences: usize) -> String {
    let mut end_idx = text.len();
    let mut count = 0usize;
    for (idx, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            count += 1;
            if count >= max_sentences {
                end_idx = idx + ch.len_utf8();
                break;
            }
        }
    }
    text[..end_idx].trim().to_string()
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
/// - Prefers local oMLX direct vision (`max_tokens: 220`, `temperature: 0.2`, `enable_thinking: false`)
///   when oMLX is selected or in Strict Offline Mode.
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

            let omlx_status = state.omlx.status();
            let omlx_base_url = state.omlx.base_url();
            let omlx_model = omlx_status
                .active_model
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    omlx_status
                        .loaded_models
                        .iter()
                        .find(|m| !m.trim().is_empty())
                        .cloned()
                })
                .or_else(|| settings.active_model.clone().filter(|s| !s.trim().is_empty()));
            let omlx_ready = omlx_base_url.is_some() && omlx_model.is_some();

            // Strict Offline Mode: NEVER spawn cloud CLIs (`claude` or `agy`).
            if settings.offline_mode {
                if let (Some(base_url), Some(model)) = (omlx_base_url, omlx_model) {
                    let api_key = state.omlx.api_key().unwrap_or_default();
                    return analyze_via_omlx(base_url, api_key, model, req, cancel).await;
                }
                return Err(SightAnalyzeError::OfflineUnavailable(
                    "Start local AI (oMLX) to use Teacher Sight in Strict Offline Mode."
                        .to_string(),
                ));
            }

            // Online mode: prefer local oMLX when running + VLM loaded (sub-1.5s direct vision),
            // or run the selected Kiosk-safe CLI (`claude` / `agy`) at `low` effort.
            if settings.engine_provider == crate::agy::PROVIDER_OMLX || omlx_ready {
                if let (Some(base_url), Some(model)) = (omlx_base_url, omlx_model) {
                    let api_key = state.omlx.api_key().unwrap_or_default();
                    return analyze_via_omlx(base_url, api_key, model, req, cancel).await;
                }
                if settings.engine_provider == crate::agy::PROVIDER_OMLX {
                    return Err(SightAnalyzeError::OfflineUnavailable(
                        "Start local AI (oMLX) or switch Tutor Engine to enable Teacher Sight."
                            .to_string(),
                    ));
                }
            }

            if settings.engine_provider == crate::claude_cli::PROVIDER_CLAUDE {
                let claude_status = state.claude.status().await;
                if !claude_status.installed {
                    return Err(SightAnalyzeError::OfflineUnavailable(
                        "Claude Code CLI is not installed and local oMLX is not running."
                            .to_string(),
                    ));
                }
                let model = settings
                    .claude_model
                    .clone()
                    .or(claude_status.default_model)
                    .unwrap_or_else(|| crate::claude_cli::DEFAULT_CLAUDE_MODEL.to_string());
                let binary_path = claude_status.binary_path.map(PathBuf::from);
                return analyze_via_claude(model, binary_path, req, cancel).await;
            }

            if settings.engine_provider == crate::agy::PROVIDER_AGY {
                let agy_status = state.agy.status().await;
                if !agy_status.installed {
                    return Err(SightAnalyzeError::OfflineUnavailable(
                        "The agy CLI is not installed and local oMLX is not running.".to_string(),
                    ));
                }
                let available_raw_ids = agy_status.available_raw_model_ids();
                let model = settings
                    .agy_model
                    .clone()
                    .or(agy_status.default_model)
                    .ok_or_else(|| {
                        SightAnalyzeError::OfflineUnavailable(
                            "No agy model is available for Teacher Sight.".to_string(),
                        )
                    })?;
                let binary_path = agy_status.binary_path.map(PathBuf::from);
                return analyze_via_agy(model, binary_path, available_raw_ids, req, cancel).await;
            }

            Err(SightAnalyzeError::OfflineUnavailable(
                "No AI engine is ready for Teacher Sight.".to_string(),
            ))
        })
    }
}

async fn analyze_via_omlx(
    base_url: String,
    api_key: String,
    model: String,
    req: SightAnalysisRequest,
    cancel: CancelToken,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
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
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        format!("data:{out_mime};base64,{b64}")
    })
    .await
    .map_err(|e| SightAnalyzeError::Failed(format!("image prep failed: {e}")))?;

    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }

    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, None);
    let messages = vec![
        ChatCompletionMessage::system(system),
        ChatCompletionMessage::user_multimodal(user, &[data_uri]),
    ];

    let mut cfg = InklingClientConfig::new(base_url, api_key, model)
        .with_thinking(false)
        .with_affinity_key("didactum-cast-sight");
    cfg.max_tokens = SIGHT_MAX_TOKENS;
    cfg.temperature = SIGHT_TEMPERATURE;

    let client = InklingClient::new(cfg);
    let resp = client
        .stream_chat_completion(&messages, &[], &cancel, |_| {})
        .await
        .map_err(|err| match err {
            TutorError::Cancelled => SightAnalyzeError::Cancelled,
            other => SightAnalyzeError::Failed(other.to_string()),
        })?;

    parse_sight_analysis_output(&resp.content)
}

async fn extract_ocr_for_cli(bytes: Vec<u8>) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        tutor::ocr_image_text(&bytes)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    })
    .await
    .ok()
    .flatten()
}

async fn analyze_via_claude(
    model: String,
    binary_path: Option<PathBuf>,
    req: SightAnalysisRequest,
    cancel: CancelToken,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    let ocr = extract_ocr_for_cli(req.image_bytes.clone()).await;
    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }
    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, ocr.as_deref());
    let chat_req = crate::claude_cli::ClaudeChatRequest {
        prompt: user,
        system_prompt: Some(system),
        model,
        effort: "low".to_string(),
        offline_mode: false,
        binary_path,
    };
    let resp = crate::claude_cli::stream_claude_chat_events(chat_req, &cancel, |_| {})
        .await
        .map_err(|err| match err {
            crate::claude_cli::ClaudeChatError::Cancelled => SightAnalyzeError::Cancelled,
            crate::claude_cli::ClaudeChatError::OfflineBlocked => {
                SightAnalyzeError::OfflineUnavailable(err.to_string())
            }
            other => SightAnalyzeError::Failed(other.to_string()),
        })?;
    parse_sight_analysis_output(&resp.text)
}

async fn analyze_via_agy(
    model: String,
    binary_path: Option<PathBuf>,
    available_raw_ids: Vec<String>,
    req: SightAnalysisRequest,
    cancel: CancelToken,
) -> Result<SightAnalysisOutput, SightAnalyzeError> {
    let ocr = extract_ocr_for_cli(req.image_bytes.clone()).await;
    if cancel.is_cancelled() {
        return Err(SightAnalyzeError::Cancelled);
    }
    let system = build_sight_system_prompt(&req.language);
    let user = build_sight_user_prompt(&req, ocr.as_deref());
    let chat_req = crate::agy::AgyChatRequest {
        prompt: format!("{system}\n\n{user}"),
        model,
        effort: "low".to_string(),
        offline_mode: false,
        binary_path,
        available_raw_ids,
    };
    let resp = crate::agy::stream_agy_chat_events(chat_req, &cancel, |_| {})
        .await
        .map_err(|err| match err {
            crate::agy::AgyChatError::Cancelled => SightAnalyzeError::Cancelled,
            crate::agy::AgyChatError::OfflineBlocked => {
                SightAnalyzeError::OfflineUnavailable(err.to_string())
            }
            other => SightAnalyzeError::Failed(other.to_string()),
        })?;
    parse_sight_analysis_output(&resp.text)
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
