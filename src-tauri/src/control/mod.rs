//! App-owned control hub: decides each peer's level and enforces S1–S10.

pub mod native;
pub mod policy;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use protocol::{ApiError, TutorStreamEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, oneshot, Notify};

use crate::state::AppEvent;

pub use policy::{authorize, env_full_allowed, is_held, refuses, Level, Refusal, Verb};

/// Maximum idle duration before a click-grant expires automatically (S4).
pub const GRANT_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Maximum wait time for the learner to click Allow or Not now (S3).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

const REAPER_TICK: Duration = Duration::from_secs(2);
const SHOW_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SLIDE_STEPS: usize = 40;
const MAX_LABEL_CHARS: usize = 40;
const ACTIVITY_RING_CAP: usize = 256;
const RENDER_TELEMETRY_CAP: usize = 32;
const RENDER_TELEMETRY_MAX_AGE: Duration = Duration::from_secs(5);
const RENDER_FAULT_GRACE: Duration = Duration::from_millis(120);
const RENDER_OUTLINE_TIMEOUT: Duration = Duration::from_millis(500);
const RENDER_FIRST_TEXT_MAX_CHARS: usize = 400;
/// The learner's own input this recent holds back an agent's act (S7).
const LEARNER_ACTIVE_SECS: f64 = 1.5;
const AGENT_SHOW_GRACE: Duration = Duration::from_millis(800);

#[derive(Debug, Clone)]
struct RenderTelemetryEntry {
    at: Instant,
    explainer_id: String,
    version: i64,
    fault: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlView {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub conversation_title: Option<String>,
    #[serde(default)]
    pub explainer_id: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<i64>,
    #[serde(default)]
    pub slide: Option<u32>,
    #[serde(default)]
    pub slide_count: Option<u32>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub focus: Option<String>,
    #[serde(default)]
    pub answered: Option<u32>,
    #[serde(default)]
    pub total: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ActivityEntry {
    pub seq: u64,
    pub at: Instant,
    pub kind: String,
    pub by_agent: bool,
    pub sentence: String,
}

#[derive(Debug, Clone)]
pub struct WaitEvent {
    pub kind: String,
    pub sentence: String,
}

#[derive(Debug, Clone)]
pub struct WaitResult {
    pub events: Vec<WaitEvent>,
    pub seq: u64,
    pub idle_s: u64,
}

struct ActivityState {
    next_seq: u64,
    ring: VecDeque<ActivityEntry>,
    last_learner_at: Instant,
    last_deck_slide: Option<usize>,
    quiz_touch_seq: u64,
    last_quiz_picks: HashMap<String, (u64, Vec<Vec<usize>>)>,
}

impl ActivityState {
    fn new() -> Self {
        Self {
            next_seq: 0,
            ring: VecDeque::with_capacity(ACTIVITY_RING_CAP),
            last_learner_at: Instant::now(),
            last_deck_slide: None,
            quiz_touch_seq: 0,
            last_quiz_picks: HashMap::new(),
        }
    }

    fn push(&mut self, kind: impl Into<String>, by_agent: bool, sentence: impl Into<String>) -> u64 {
        let now = Instant::now();
        self.next_seq += 1;
        let seq = self.next_seq;
        let kind_str = kind.into();
        if !by_agent && !matches!(kind_str.as_str(), "turn_started" | "turn_done") {
            self.last_learner_at = now;
        }
        if self.ring.len() >= ACTIVITY_RING_CAP {
            self.ring.pop_front();
        }
        self.ring.push_back(ActivityEntry {
            seq,
            at: now,
            kind: kind_str,
            by_agent,
            sentence: sentence.into(),
        });
        seq
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowRequest {
    #[serde(default)]
    pub artifact: Option<String>,
    #[serde(default)]
    pub version: Option<i64>,
    #[serde(default)]
    pub slide: Option<u32>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub point: Option<String>,
    #[serde(default)]
    pub conversation: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShowResult {
    pub outcome: String,
}

#[derive(Debug, Clone)]
pub struct ShowingSummary {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub version: i64,
}

#[derive(Debug, Clone)]
struct ControlReply {
    ok: bool,
    outcome: Option<String>,
    error: Option<String>,
}

/// Who holds control and who is asking, as of `rev`. Labels can collide, so the UI takes
/// this instead of counting `ended` events.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Live {
    pub rev: u64,
    pub active: Vec<String>,
    /// The oldest request still waiting for the learner.
    pub request: Option<LiveRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRequest {
    pub id: String,
    pub label: String,
}

/// An act waits while the learner is using the app. Input no newer than the learner's Allow is
/// the Allow click itself, so it does not count.
pub fn learner_is_active(input_age_secs: f64, since_allow: Option<Duration>) -> bool {
    input_age_secs < LEARNER_ACTIVE_SECS
        && since_allow.is_none_or(|since| input_age_secs < since.as_secs_f64())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlEvent {
    Request {
        id: String,
        label: String,
        live: Live,
    },
    Granted {
        label: String,
        live: Live,
    },
    Ended {
        label: String,
        reason: String,
        live: Live,
    },
    Pointer {
        mode: String,
        x: f64,
        y: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        w: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        h: Option<f64>,
    },
    Show {
        id: String,
        level: String,
        op: Value,
    },
}

#[derive(Debug, Clone)]
pub struct Grant {
    pub label: String,
    pub pid: i32,
    pub by_click: bool,
    pub last_call: Instant,
    pub allowed_at: Instant,
}

struct PendingRequest {
    peer: [u8; 32],
    pid: i32,
    label: String,
    asked_at: Instant,
    /// Every call from this peer that is waiting on the one prompt.
    waiters: Vec<oneshot::Sender<Result<(), Refusal>>>,
}

struct HubInner {
    grants: Mutex<HashMap<[u8; 32], Grant>>,
    pending: Mutex<HashMap<String, PendingRequest>>,
    show_waiters: Mutex<HashMap<String, oneshot::Sender<ControlReply>>>,
    showing: Mutex<Option<ShowingSummary>>,
    view: Mutex<Option<ControlView>>,
    activity: Mutex<ActivityState>,
    activity_notify: Arc<Notify>,
    render_telemetry: Mutex<VecDeque<RenderTelemetryEntry>>,
    render_notify: Arc<Notify>,
    turn_running: AtomicBool,
    has_internal_tap: AtomicBool,
    agent_show_until: Mutex<Option<Instant>>,
    app_handle: Mutex<Option<tauri::AppHandle>>,
    event_tx: broadcast::Sender<AppEvent>,
    env_full: bool,
    idle_timeout: Duration,
    reaper_running: AtomicBool,
    live_rev: Mutex<u64>,
}

pub struct ControlHub {
    inner: Arc<HubInner>,
}

impl ControlHub {
    pub fn new(data_dir: &Path, event_tx: broadcast::Sender<AppEvent>) -> Self {
        let default = protocol::control::default_data_dir()
            .unwrap_or_else(|| PathBuf::from(".").join(protocol::control::DATA_DIR_NAME));
        let env_full = env_full_allowed(
            std::env::var("DIDACTUM_CONTROL").ok().as_deref(),
            data_dir,
            &default,
        );
        Self::with_env_full_and_events(env_full, event_tx)
    }

    pub fn with_env_full(env_full: bool) -> Self {
        let (event_tx, _) = broadcast::channel(64);
        Self::with_env_full_and_events(env_full, event_tx)
    }

    pub fn with_env_full_and_events(
        env_full: bool,
        event_tx: broadcast::Sender<AppEvent>,
    ) -> Self {
        let hub = Self {
            inner: Arc::new(HubInner {
                grants: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                show_waiters: Mutex::new(HashMap::new()),
                showing: Mutex::new(None),
                view: Mutex::new(None),
                activity: Mutex::new(ActivityState::new()),
                activity_notify: Arc::new(Notify::new()),
                render_telemetry: Mutex::new(VecDeque::with_capacity(RENDER_TELEMETRY_CAP)),
                render_notify: Arc::new(Notify::new()),
                turn_running: AtomicBool::new(false),
                has_internal_tap: AtomicBool::new(false),
                agent_show_until: Mutex::new(None),
                app_handle: Mutex::new(None),
                event_tx,
                env_full,
                idle_timeout: GRANT_IDLE_TIMEOUT,
                reaper_running: AtomicBool::new(false),
                live_rev: Mutex::new(0),
            }),
        };
        hub.spawn_tutor_event_tap();
        hub
    }

    fn spawn_tutor_event_tap(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        let mut rx = self.inner.event_tx.subscribe();
        self.inner.has_internal_tap.store(true, Ordering::SeqCst);
        handle.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(AppEvent::TutorEvent(ev)) => match ev {
                        TutorStreamEvent::ThinkingDelta { .. }
                        | TutorStreamEvent::TextDelta { .. }
                        | TutorStreamEvent::ToolStarted { .. }
                        | TutorStreamEvent::StageOps { .. } => {
                            if !inner.turn_running.swap(true, Ordering::SeqCst) {
                                inner.record_activity("turn_started", true, "tutor turn started");
                            }
                        }
                        TutorStreamEvent::Done { .. } | TutorStreamEvent::Error { .. } => {
                            inner.turn_running.store(false, Ordering::SeqCst);
                            inner.record_activity("turn_done", true, "tutor turn finished");
                        }
                        _ => {}
                    },
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    pub fn env_full(&self) -> bool {
        self.inner.env_full
    }

    pub fn set_app_handle(&self, app: tauri::AppHandle) {
        *self
            .inner
            .app_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(app);
    }

    pub fn app_handle(&self) -> Option<tauri::AppHandle> {
        self.inner
            .app_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<AppEvent> {
        self.inner.event_tx.subscribe()
    }

    pub fn emit_control(&self, event: ControlEvent) {
        let _ = self.inner.event_tx.send(AppEvent::Control(event));
    }

    /// Who holds control and who is asking, for a UI that has just loaded.
    pub fn live(&self) -> Live {
        let rev = self
            .inner
            .live_rev
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.inner.snapshot(*rev)
    }

    /// How long ago the learner clicked Allow for `peer`; `None` without a grant.
    pub fn since_allow(&self, peer: &[u8; 32]) -> Option<Duration> {
        self.inner
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(peer)
            .map(|g| g.allowed_at.elapsed())
    }

    pub fn emit_pointer(&self, mode: &str, x: f64, y: f64, w: Option<f64>, h: Option<f64>) {
        self.emit_control(ControlEvent::Pointer {
            mode: mode.to_string(),
            x,
            y,
            w,
            h,
        });
    }

    pub fn record_showing(&self, id: &str, slug: &str, title: &str, version: i64) {
        let mut slot = self
            .inner
            .showing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(ShowingSummary {
            id: id.to_string(),
            slug: slug.to_string(),
            title: title.to_string(),
            version,
        });
    }

    pub fn current_showing(&self) -> Option<ShowingSummary> {
        self.inner
            .showing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn current_view(&self) -> Option<ControlView> {
        let mut view = self
            .inner
            .view
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        if view.answered.is_none() || view.total.is_none() {
            if let Some(id) = view.explainer_id.as_deref() {
                if let Some((answered, total)) = self.quiz_progress_for(id) {
                    view.answered = Some(answered as u32);
                    view.total = Some(total as u32);
                }
            }
        }
        Some(view)
    }

    pub fn last_learner_activity(&self) -> Option<ActivityEntry> {
        let guard = self
            .inner
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .ring
            .iter()
            .rev()
            .find(|e| {
                !e.by_agent
                    && !matches!(e.kind.as_str(), "turn_started" | "turn_done" | "said" | "opened")
            })
            .cloned()
    }

    fn quiz_progress_for(&self, explainer_id: &str) -> Option<(usize, usize)> {
        let prefix = format!("{explainer_id}:");
        let guard = self
            .inner
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let rows = guard
            .last_quiz_picks
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .max_by_key(|(_, (seq, _))| *seq)
            .map(|(_, (_, rows))| rows)?;
        if rows.is_empty() {
            return None;
        }
        let answered = rows.iter().filter(|r| !r.is_empty()).count();
        Some((answered, rows.len()))
    }

    /// Returns `true` when a live UI (desktop window or connected headless SSE frontend) is
    /// present and not switched away from Studio, so an announced artifact can actually render.
    pub fn can_render(&self) -> bool {
        let in_non_studio_view = self
            .inner
            .view
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|v| {
                let m = v.mode.trim();
                !m.is_empty() && !m.eq_ignore_ascii_case("studio")
            });
        if in_non_studio_view {
            return false;
        }
        if self.app_handle().is_some() {
            return true;
        }
        let internal = usize::from(self.inner.has_internal_tap.load(Ordering::SeqCst));
        self.inner.event_tx.receiver_count() > internal
    }

    pub fn current_seq(&self) -> u64 {
        self.inner
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_seq
    }

    /// Drops stale render telemetry for this exact `(explainer_id, version)` right before
    /// announcing it so `await_render` only consumes telemetry from the newly announced render.
    pub fn begin_render_watch(&self, explainer_id: &str, version: i64) {
        let mut queue = self
            .inner
            .render_telemetry
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.retain(|e| !(e.explainer_id == explainer_id && e.version == version));
    }

    fn take_matching_render_telemetry(
        &self,
        explainer_id: &str,
        version: i64,
    ) -> Option<RenderTelemetryEntry> {
        let mut queue = self
            .inner
            .render_telemetry
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.retain(|e| e.at.elapsed() <= RENDER_TELEMETRY_MAX_AGE);
        let pos = queue
            .iter()
            .position(|e| e.explainer_id == explainer_id && e.version == version)?;
        queue.remove(pos)
    }

    /// Waits up to `within` for `telemetry_record_explainer` (`renderMs` or `kitFaultKind`) for
    /// the newly announced artifact, and when a desktop window exists reads the lesson-frame
    /// outline for `clipped` count and the first 400 chars of visible text.
    ///
    /// Because the web stage emits `renderMs` at the `onReady` handshake and flushes buffered
    /// load-time faults over the newly opened MessagePort right afterwards, seeing `renderMs`
    /// alone opens a short grace window (`RENDER_FAULT_GRACE`, bounded by `within`) so any
    /// immediately following `kitFaultKind` is caught instead of returning a false `ok: true`.
    pub async fn await_render(
        &self,
        explainer_id: &str,
        version: i64,
        within: Duration,
    ) -> Option<tutor::RenderReceipt> {
        let deadline = tokio::time::Instant::now() + within;
        let mut saw_render = false;
        let mut fault_deadline: Option<tokio::time::Instant> = None;
        let mut fault: Option<String> = None;

        loop {
            let notified = self.inner.render_notify.notified();
            while let Some(found) = self.take_matching_render_telemetry(explainer_id, version) {
                saw_render = true;
                if let Some(kind) = found.fault {
                    fault = Some(kind);
                    break;
                }
                if fault_deadline.is_none() {
                    let grace_end = tokio::time::Instant::now() + RENDER_FAULT_GRACE;
                    fault_deadline = Some(grace_end.min(deadline));
                }
            }
            if fault.is_some() {
                break;
            }
            let wait_until = fault_deadline.unwrap_or(deadline);
            let rem = wait_until.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                if !saw_render {
                    return None;
                }
                break;
            }
            let _ = tokio::time::timeout(rem, notified).await;
        }

        let (clipped, first_text) = if let Some(app) = self.app_handle() {
            match tokio::time::timeout(
                RENDER_OUTLINE_TIMEOUT,
                native::eval(&app, 1, "outline", serde_json::json!({})),
            )
            .await
            {
                Ok(Ok(val)) => summarize_outline_for_receipt(&val),
                _ => (0, String::new()),
            }
        } else {
            (0, String::new())
        };

        if fault.is_none() {
            while let Some(late) = self.take_matching_render_telemetry(explainer_id, version) {
                if let Some(kind) = late.fault {
                    fault = Some(kind);
                    break;
                }
            }
        }

        Some(tutor::RenderReceipt {
            ok: fault.is_none(),
            fault,
            clipped,
            first_text,
        })
    }

    pub fn turn_running(&self) -> bool {
        self.inner.turn_running.load(Ordering::SeqCst)
    }

    fn mark_agent_show_window(&self, duration: Duration) {
        let until = Instant::now() + duration;
        let mut slot = self
            .inner
            .agent_show_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(until);
    }

    fn is_agent_show_active(&self) -> bool {
        let slot = self
            .inner
            .agent_show_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.is_some_and(|until| Instant::now() <= until)
    }

    pub fn update_view(&self, mut view: ControlView, by_agent: bool) {
        if let Some(focus) = view.focus.as_mut() {
            if focus.chars().count() > 600 {
                *focus = focus.chars().take(600).collect();
            }
        }
        let prev = {
            let mut slot = self
                .inner
                .view
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            slot.replace(view.clone())
        };

        if let (Some(id), Some(title)) = (view.explainer_id.as_deref(), view.title.as_deref()) {
            self.record_showing(
                id,
                view.slug.as_deref().unwrap_or(id),
                title,
                view.version.unwrap_or(1),
            );
        } else if view.explainer_id.is_none() {
            *self
                .inner
                .showing
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }

        let agent = by_agent || self.is_agent_show_active();
        if let Some(prev) = prev {
            let mode_changed = prev.mode != view.mode;
            let artifact_changed = prev.explainer_id != view.explainer_id;
            let slide_changed = prev.slide != view.slide && view.slide.is_some();
            if mode_changed || artifact_changed || slide_changed {
                let sentence = if slide_changed {
                    format!("moved to slide {}", view.slide.unwrap_or(1))
                } else if artifact_changed {
                    match view.title.as_deref().or(view.explainer_id.as_deref()) {
                        Some(name) => format!("opened \"{name}\""),
                        None => "returned to Library".to_string(),
                    }
                } else {
                    format!("moved to {}", format_mode_label(&view.mode))
                };
                self.inner.record_activity("moved", agent, sentence);
            }
        }
    }

    pub async fn wait(
        &self,
        wait_for: &str,
        since: Option<u64>,
        timeout: Duration,
    ) -> Result<WaitResult, String> {
        let mode = wait_for.trim();
        if !matches!(mode, "learner" | "turn" | "idle") {
            return Err(format!(
                "unknown wait target '{mode}' (expected learner|turn|idle)"
            ));
        }

        let cursor = since.unwrap_or_else(|| self.current_seq());
        let deadline = tokio::time::Instant::now() + timeout;

        if mode == "idle" {
            loop {
                let notified = self.inner.activity_notify.notified();
                if !self.turn_running() {
                    let (events, seq, idle_s) = self.collect_matching(cursor, |e| {
                        matches!(e.kind.as_str(), "turn_started" | "turn_done")
                    });
                    return Ok(WaitResult {
                        events,
                        seq,
                        idle_s,
                    });
                }
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    let (events, seq, idle_s) = self.collect_matching(cursor, |e| {
                        matches!(e.kind.as_str(), "turn_started" | "turn_done")
                    });
                    return Ok(WaitResult {
                        events,
                        seq,
                        idle_s,
                    });
                }
                let _ = tokio::time::timeout(rem, notified).await;
            }
        }

        loop {
            let notified = self.inner.activity_notify.notified();
            let ready = match mode {
                "learner" => {
                    let (events, seq, idle_s) = self.collect_matching(cursor, |e| {
                        !e.by_agent && !matches!(e.kind.as_str(), "turn_started" | "turn_done")
                    });
                    if !events.is_empty() {
                        Some(WaitResult {
                            events,
                            seq,
                            idle_s,
                        })
                    } else {
                        None
                    }
                }
                "turn" => {
                    let (events, seq, idle_s) = self.collect_matching(cursor, |e| {
                        matches!(e.kind.as_str(), "turn_started" | "turn_done")
                    });
                    if events.iter().any(|e| e.kind == "turn_done") {
                        Some(WaitResult {
                            events,
                            seq,
                            idle_s,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(res) = ready {
                return Ok(res);
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                let (_, seq, idle_s) = self.collect_matching(cursor, |_| false);
                return Ok(WaitResult {
                    events: Vec::new(),
                    seq,
                    idle_s,
                });
            }
            let _ = tokio::time::timeout(rem, notified).await;
        }
    }

    fn collect_matching<F>(&self, cursor: u64, pred: F) -> (Vec<WaitEvent>, u64, u64)
    where
        F: Fn(&ActivityEntry) -> bool,
    {
        let guard = self
            .inner
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let events = guard
            .ring
            .iter()
            .filter(|e| e.seq > cursor && pred(e))
            .map(|e| WaitEvent {
                kind: e.kind.clone(),
                sentence: e.sentence.clone(),
            })
            .collect();
        let idle_s = guard.last_learner_at.elapsed().as_secs();
        (events, guard.next_seq, idle_s)
    }

    pub fn reply_show(
        &self,
        id: &str,
        ok: bool,
        outcome: Option<String>,
        error: Option<String>,
    ) -> bool {
        let tx = self
            .inner
            .show_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        if let Some(tx) = tx {
            let _ = tx.send(ControlReply { ok, outcome, error });
            true
        } else {
            false
        }
    }

    /// Executes a `show` request (artifact, version, slide, view, point, conversation, source).
    pub async fn show(
        &self,
        state: &Arc<crate::state::AppState>,
        app: Option<&tauri::AppHandle>,
        level: Level,
        req: ShowRequest,
    ) -> Result<ShowResult, String> {
        if level == Level::Tutor && (req.conversation.is_some() || req.source.is_some()) {
            return Err(
                "Tutor reach cannot open conversations or sources; Full control is required."
                    .to_string(),
            );
        }
        if let Some(view) = req.view.as_deref() {
            if !matches!(view, "studio" | "review" | "graph") {
                return Err(format!(
                    "unknown view '{view}' (expected studio|review|graph)"
                ));
            }
        }
        if req.artifact.is_none()
            && req.slide.is_none()
            && req.view.is_none()
            && req.point.is_none()
            && req.conversation.is_none()
            && req.source.is_none()
        {
            return Err(
                "show requires at least one of artifact, slide, view, point, conversation, or source"
                    .to_string(),
            );
        }

        let mut outcome = "unchanged".to_string();
        let has_ui_op = req.artifact.is_some()
            || req.view.is_some()
            || req.conversation.is_some()
            || req.source.is_some();

        if has_ui_op {
            self.mark_agent_show_window(Duration::from_secs(6));
            let mut op = serde_json::Map::new();
            if let Some(art) = req.artifact.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let detail = state
                    .db()
                    .get_explainer(art)
                    .map_err(|e| format!("artifact '{art}' not found: {e}"))?;
                let ver = req.version.unwrap_or(detail.summary.current_version);
                op.insert(
                    "artifact".to_string(),
                    serde_json::json!({
                        "id": detail.summary.id,
                        "slug": detail.summary.slug,
                        "version": ver,
                        "title": detail.summary.title,
                        "kind": detail.summary.kind.as_str(),
                    }),
                );
            }
            if let Some(view) = req.view.as_deref() {
                op.insert("view".to_string(), Value::String(view.to_string()));
            }
            if let Some(conv) = req.conversation.as_deref() {
                op.insert("conversation".to_string(), Value::String(conv.to_string()));
            }
            if let Some(src) = req.source.as_deref() {
                op.insert("source".to_string(), Value::String(src.to_string()));
            }

            let id = uuid::Uuid::new_v4().simple().to_string();
            let (tx, rx) = oneshot::channel::<ControlReply>();
            {
                let mut waiters = self
                    .inner
                    .show_waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                waiters.insert(id.clone(), tx);
            }
            self.emit_control(ControlEvent::Show {
                id: id.clone(),
                level: level.as_str().to_string(),
                op: Value::Object(op),
            });

            let reply = match tokio::time::timeout(SHOW_REPLY_TIMEOUT, rx).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(_)) => {
                    self.inner
                        .show_waiters
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id);
                    return Err("show UI reply channel closed".to_string());
                }
                Err(_) => {
                    self.inner
                        .show_waiters
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id);
                    return Err("timed out waiting for UI to apply show".to_string());
                }
            };
            if !reply.ok {
                return Err(reply.error.unwrap_or_else(|| "show failed in UI".to_string()));
            }
            if let Some(out) = reply.outcome {
                outcome = out;
            }
            self.mark_agent_show_window(AGENT_SHOW_GRACE);
        }

        if let Some(target_slide) = req.slide {
            self.mark_agent_show_window(Duration::from_secs(6));
            if target_slide == 0 {
                return Err("slide must be >= 1".to_string());
            }
            let mut deck_rx = state.cast.subscribe_deck_state();
            let deck = match state.cast.deck_state().filter(|d| d.slide_count > 0) {
                Some(d) => d,
                None => {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
                    loop {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            return Err("no slideshow deck is open on stage".to_string());
                        }
                        if tokio::time::timeout(remaining, deck_rx.changed())
                            .await
                            .is_err()
                        {
                            return Err("no slideshow deck is open on stage".to_string());
                        }
                        if let Some(d) = deck_rx.borrow().clone().filter(|d| d.slide_count > 0) {
                            break d;
                        }
                    }
                }
            };
            let target_idx = (target_slide - 1) as usize;
            if target_idx >= deck.slide_count {
                return Err(format!(
                    "slide {target_slide} is out of range (deck has {} slides)",
                    deck.slide_count
                ));
            }
            let mut cur_idx = deck.slide_index;
            let delta = target_idx as isize - cur_idx as isize;
            if delta != 0 {
                let action = if delta > 0 { "next" } else { "prev" };
                let steps = delta.unsigned_abs().min(MAX_SLIDE_STEPS);
                for _ in 0..steps {
                    if cur_idx == target_idx {
                        break;
                    }
                    let mut step_rx = state.cast.subscribe_deck_state();
                    let prev_idx = cur_idx;
                    state.emit(AppEvent::DeckCommand(crate::cast::DeckCommandEvent {
                        action: action.to_string(),
                    }));
                    let step_deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
                    loop {
                        let rem = step_deadline
                            .saturating_duration_since(tokio::time::Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        if tokio::time::timeout(rem, step_rx.changed()).await.is_err() {
                            break;
                        }
                        if let Some(next_deck) = step_rx.borrow().clone() {
                            if next_deck.slide_index != prev_idx {
                                cur_idx = next_deck.slide_index;
                                break;
                            }
                        }
                    }
                }
                if outcome == "unchanged" {
                    outcome = "opened".to_string();
                }
            }
            self.mark_agent_show_window(AGENT_SHOW_GRACE);
        }

        if let Some(point_raw) = req.point.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let app = app.ok_or_else(|| "no window".to_string())?;
            let stage_val = native::eval(app, 0, "stage", serde_json::json!({})).await?;
            let iframe_offset = stage_val
                .get("iframe")
                .or(Some(&stage_val))
                .and_then(|v| Some((v.get("x")?.as_f64()?, v.get("y")?.as_f64()?)))
                .unwrap_or((0.0, 0.0));

            let is_s_ref = point_raw.starts_with('s')
                && point_raw.len() > 1
                && point_raw[1..].bytes().all(|b| b.is_ascii_digit());
            let is_m_ref = point_raw.starts_with('m')
                && point_raw.len() > 1
                && point_raw[1..].bytes().all(|b| b.is_ascii_digit());

            let (frame, loc_val) = if is_s_ref || point_raw.starts_with('#') {
                match native::eval(
                    app,
                    1,
                    "locate",
                    serde_json::json!({ "ref": point_raw, "reveal": true }),
                )
                .await
                {
                    Ok(v) => (1, v),
                    Err(_) if point_raw.starts_with('#') => {
                        let v = native::eval(
                            app,
                            0,
                            "locate",
                            serde_json::json!({ "ref": point_raw, "reveal": true }),
                        )
                        .await?;
                        (0, v)
                    }
                    Err(e) => return Err(e),
                }
            } else if is_m_ref && level == Level::Full {
                let v = native::eval(
                    app,
                    0,
                    "locate",
                    serde_json::json!({ "ref": point_raw, "reveal": true }),
                )
                .await?;
                (0, v)
            } else {
                let v = native::eval(
                    app,
                    1,
                    "locate",
                    serde_json::json!({ "text": point_raw, "reveal": true }),
                )
                .await?;
                (1, v)
            };

            let x = loc_val
                .get("x")
                .and_then(Value::as_f64)
                .ok_or_else(|| "point locate missing x".to_string())?;
            let y = loc_val
                .get("y")
                .and_then(Value::as_f64)
                .ok_or_else(|| "point locate missing y".to_string())?;
            let w = loc_val.get("w").and_then(Value::as_f64);
            let h = loc_val.get("h").and_then(Value::as_f64);
            let (wx, wy) = if frame == 1 {
                (x + iframe_offset.0, y + iframe_offset.1)
            } else {
                (x, y)
            };
            self.emit_pointer("point", wx, wy, w, h);
            if outcome == "unchanged" {
                outcome = "opened".to_string();
            }
        }

        Ok(ShowResult { outcome })
    }

    pub fn active_grant_labels(&self) -> Vec<String> {
        self.inner
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|g| g.label.clone())
            .collect()
    }

    pub fn level(
        &self,
        peer: &[u8; 32],
        verb: Verb,
        kiosk_active: bool,
        reach_cap: Option<Level>,
    ) -> Result<Level, Refusal> {
        let now = Instant::now();
        let mut expired_label: Option<String> = None;
        let has_grant = {
            let mut grants = self
                .inner
                .grants
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(grant) = grants.get_mut(peer) {
                if now.saturating_duration_since(grant.last_call) >= self.inner.idle_timeout {
                    if let Some(removed) = grants.remove(peer) {
                        expired_label = Some(removed.label);
                    }
                    false
                } else {
                    grant.last_call = now;
                    true
                }
            } else {
                false
            }
        };
        if let Some(label) = expired_label {
            self.inner.emit_ended(label, "timeout");
        }
        let granted = has_grant || self.inner.env_full;
        let level = authorize(verb, granted, kiosk_active)?;
        match reach_cap {
            Some(Level::Tutor) if verb == Verb::Act => Err(Refusal::NeedsAllow),
            Some(Level::Tutor) => Ok(Level::Tutor),
            Some(Level::Full) | None => Ok(level),
        }
    }

    /// Requests Full control for `peer` from the learner in the titlebar strip (S3).
    /// Returns immediately if a grant or `env_full` is already live, refuses immediately in Kiosk,
    /// otherwise emits `ControlEvent::Request` and waits up to 60 s for `decide()`.
    pub async fn request(
        &self,
        peer: [u8; 32],
        pid: i32,
        label: String,
        kiosk_active: bool,
    ) -> Result<(), Refusal> {
        if kiosk_active {
            return Err(Refusal::Kiosk);
        }
        if self.inner.env_full {
            return Ok(());
        }
        let expired = {
            let mut grants = self
                .inner
                .grants
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(grant) = grants.get_mut(&peer) {
                if grant.last_call.elapsed() < self.inner.idle_timeout {
                    grant.last_call = Instant::now();
                    return Ok(());
                }
            }
            grants.remove(&peer)
        };
        if let Some(grant) = expired {
            self.inner.emit_ended(grant.label, "timeout");
        }

        let (tx, rx) = oneshot::channel::<Result<(), Refusal>>();
        let (id, label, raised) = {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some((id, asked)) = pending.iter_mut().find(|(_, req)| req.peer == peer) {
                asked.waiters.push(tx);
                (id.clone(), asked.label.clone(), false)
            } else {
                let id = uuid::Uuid::new_v4().simple().to_string();
                pending.insert(
                    id.clone(),
                    PendingRequest {
                        peer,
                        pid,
                        label: label.clone(),
                        asked_at: Instant::now(),
                        waiters: vec![tx],
                    },
                );
                (id, label, true)
            }
        };
        if raised {
            self.inner.emit_live(|live| ControlEvent::Request {
                id: id.clone(),
                label: label.clone(),
                live,
            });
        }

        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_closed)) => {
                self.remove_pending_quietly(&id);
                Err(Refusal::Declined)
            }
            Err(_elapsed) => {
                let removed = self.remove_pending_quietly(&id);
                if removed {
                    self.inner.emit_ended(label, "timeout");
                }
                Err(Refusal::Declined)
            }
        }
    }

    fn remove_pending_quietly(&self, id: &str) -> bool {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
            .is_some()
    }

    /// Resolves a pending titlebar consent request (`control_decide`).
    pub fn decide(&self, id: &str, allow: bool, kiosk_active: bool) -> bool {
        let Some(req) = self
            .inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
        else {
            return false;
        };

        if allow && !kiosk_active {
            {
                let mut grants = self
                    .inner
                    .grants
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                grants.insert(
                    req.peer,
                    Grant {
                        label: req.label.clone(),
                        pid: req.pid,
                        by_click: true,
                        last_call: Instant::now(),
                        allowed_at: Instant::now(),
                    },
                );
            }
            self.ensure_reaper();
            self.inner.emit_live(|live| ControlEvent::Granted {
                label: req.label,
                live,
            });
            for tx in req.waiters {
                let _ = tx.send(Ok(()));
            }
        } else {
            let (refusal, reason) = if kiosk_active {
                (Refusal::Kiosk, "kiosk")
            } else {
                (Refusal::Declined, "declined")
            };
            self.inner.emit_ended(req.label, reason);
            for tx in req.waiters {
                let _ = tx.send(Err(refusal));
            }
        }
        true
    }

    /// Immediately ends every click-grant and cancels any pending request (`control_stop`, app quit).
    pub fn stop(&self) {
        self.clear_click_grants_and_pending("stopped", Refusal::Declined);
    }

    fn clear_click_grants_and_pending(&self, reason: &str, pending_refusal: Refusal) {
        let removed_grants: Vec<String> = {
            let mut grants = self
                .inner
                .grants
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut removed = Vec::new();
            grants.retain(|_, g| {
                if g.by_click {
                    removed.push(g.label.clone());
                    false
                } else {
                    true
                }
            });
            removed
        };

        let pending_reqs: Vec<PendingRequest> = {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pending.drain().map(|(_, req)| req).collect()
        };

        for label in removed_grants {
            self.inner.emit_ended(label, reason);
        }
        for req in pending_reqs {
            for tx in req.waiters {
                let _ = tx.send(Err(pending_refusal));
            }
            self.inner.emit_ended(req.label, reason);
        }
    }

    /// Prunes grants whose peer PID has exited (`kill(pid, 0)`) or whose `last_call`
    /// exceeded `GRANT_IDLE_TIMEOUT` (15 minutes). Emits `ControlEvent::Ended` for each.
    pub fn prune_grants(&self) -> usize {
        self.inner.prune_grants_with(is_pid_alive)
    }

    fn ensure_reaper(&self) {
        if self
            .inner
            .reaper_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.inner.reaper_running.store(false, Ordering::SeqCst);
            return;
        };
        let inner = Arc::clone(&self.inner);
        handle.spawn(async move {
            loop {
                tokio::time::sleep(REAPER_TICK).await;
                inner.prune_grants_with(is_pid_alive);
                let empty = inner
                    .grants
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_empty();
                if empty {
                    inner.reaper_running.store(false, Ordering::SeqCst);
                    // Re-check in case a grant landed right before we cleared the flag.
                    let still_empty = inner
                        .grants
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_empty();
                    if still_empty {
                        break;
                    }
                    if inner
                        .reaper_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
    }

    pub fn on_command(&self, cmd: &str, args: &Value) -> Result<(), ApiError> {
        let now = Instant::now();
        let any_click_grant = {
            let grants = self
                .inner
                .grants
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            grants
                .values()
                .any(|g| g.by_click && now.saturating_duration_since(g.last_call) < self.inner.idle_timeout)
        };
        if refuses(any_click_grant, cmd, args) {
            return Err(ApiError::bad_request("control_held"));
        }
        match cmd {
            "kiosk_enable" => {
                self.clear_click_grants_and_pending("kiosk", Refusal::Kiosk);
            }
            "profiles_switch" => {
                self.clear_click_grants_and_pending("profile_switch", Refusal::Declined);
            }
            _ => {}
        }

        self.tap_command_activity(cmd, args);
        Ok(())
    }

    fn tap_command_activity(&self, cmd: &str, args: &Value) {
        let explicit_agent = args.get("by").and_then(Value::as_str) == Some("agent");
        let agent_show = explicit_agent || self.is_agent_show_active();
        match cmd {
            "open_explainer_showing" => {
                let target = args
                    .get("idOrSlug")
                    .and_then(Value::as_str)
                    .unwrap_or("lesson");
                self.inner
                    .record_activity("opened", agent_show, format!("opened \"{target}\""));
            }
            "explainer_action" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("action");
                let mut payload = args.get("payload").cloned().unwrap_or(Value::Null);
                db::spoilers::strip_spoilers_value(&mut payload);
                let sentence = format_explainer_action_sentence(name, &payload);
                self.inner.record_activity("did", explicit_agent, sentence);
            }
            "explainer_store_patch" => {
                if let Some(sentence) = self.detect_quiz_store_answer(args) {
                    self.inner.record_activity("did", explicit_agent, sentence);
                }
            }
            "rate_flashcard" => {
                let rating = args
                    .get("rating")
                    .and_then(Value::as_str)
                    .unwrap_or("good");
                self.inner
                    .record_activity("rated", explicit_agent, format!("rated card {rating}"));
            }
            "cast_update_deck_state" => {
                if let Some(ds) = args.get("deckState").and_then(Value::as_object) {
                    let slide_index = ds
                        .get("slideIndex")
                        .or_else(|| ds.get("slide_index"))
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    let slide_count = ds
                        .get("slideCount")
                        .or_else(|| ds.get("slide_count"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if let Some(idx) = slide_index {
                        if slide_count > 0 {
                            let changed = {
                                let mut act = self
                                    .inner
                                    .activity
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                let prev = act.last_deck_slide.replace(idx);
                                prev.is_some() && prev != Some(idx)
                            };
                            if changed {
                                self.inner.record_activity(
                                    "slide",
                                    agent_show,
                                    format!("moved to slide {}", idx + 1),
                                );
                            }
                        }
                    }
                } else {
                    let mut act = self
                        .inner
                        .activity
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    act.last_deck_slide = None;
                }
            }
            "send_chat_message" => {
                let auto_continue = args
                    .get("continueArc")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !auto_continue {
                    self.inner
                        .record_activity("said", explicit_agent, "sent a message");
                }
            }
            "submit_subject_exam" => {
                self.inner
                    .record_activity("submitted", explicit_agent, "submitted exam");
            }
            "telemetry_record_explainer" => {
                let has_render_ms = args
                    .get("renderMs")
                    .and_then(Value::as_f64)
                    .is_some_and(|ms| ms.is_finite() && ms >= 0.0);
                let fault = args
                    .get("kitFaultKind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let explainer_id = args
                    .get("explainerId")
                    .or_else(|| args.get("explainer_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let version = args.get("version").and_then(Value::as_i64).filter(|v| *v >= 1);
                if has_render_ms || fault.is_some() {
                    if let (Some(explainer_id), Some(version)) = (explainer_id, version) {
                        let mut queue = self
                            .inner
                            .render_telemetry
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if queue.len() >= RENDER_TELEMETRY_CAP {
                            queue.pop_front();
                        }
                        queue.push_back(RenderTelemetryEntry {
                            at: Instant::now(),
                            explainer_id,
                            version,
                            fault,
                        });
                        drop(queue);
                        self.inner.render_notify.notify_waiters();
                    }
                }
            }
            _ => {}
        }
    }

    fn detect_quiz_store_answer(&self, args: &Value) -> Option<String> {
        let explainer_id = args.get("explainerId").and_then(Value::as_str).unwrap_or("");
        let changes = args.get("changes").and_then(Value::as_array)?;
        for entry in changes {
            let pair = entry.as_array()?;
            if pair.len() != 2 {
                continue;
            }
            let key = pair[0].as_str()?;
            if !key.starts_with("quiz-") {
                continue;
            }
            let raw_val = if let Some(arr) = pair[1].as_array() {
                Value::Array(arr.clone())
            } else if let Some(s) = pair[1].as_str() {
                serde_json::from_str::<Value>(s).ok()?
            } else {
                continue;
            };
            let rows = raw_val.as_array()?;
            let parsed: Vec<Vec<usize>> = rows
                .iter()
                .map(|r| {
                    r.as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_u64().map(|n| n as usize))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
                .collect();

            let cache_key = format!("{explainer_id}:{key}");
            let mut act = self
                .inner
                .activity
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let prev = act
                .last_quiz_picks
                .get(&cache_key)
                .map(|(_, rows)| rows.clone())
                .unwrap_or_default();
            let mut chosen: Option<(usize, usize)> = None;
            for (q_idx, row) in parsed.iter().enumerate() {
                let prev_len = prev.get(q_idx).map_or(0, Vec::len);
                if row.len() > prev_len {
                    if let Some(&choice_idx) = row.last() {
                        chosen = Some((q_idx, choice_idx));
                    }
                }
            }
            act.quiz_touch_seq += 1;
            let touch = act.quiz_touch_seq;
            act.last_quiz_picks.insert(cache_key, (touch, parsed));
            if let Some((q_idx, choice_idx)) = chosen {
                let letter = choice_label(choice_idx);
                return Some(format!("answered question {} with {letter}", q_idx + 1));
            }
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn insert_click_grant(&self, peer: [u8; 32], label: impl Into<String>) {
        self.insert_click_grant_with_pid(peer, std::process::id() as i32, label);
    }

    #[cfg(test)]
    pub(crate) fn insert_click_grant_with_pid(
        &self,
        peer: [u8; 32],
        pid: i32,
        label: impl Into<String>,
    ) {
        let mut grants = self
            .inner
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        grants.insert(
            peer,
            Grant {
                label: label.into(),
                pid,
                by_click: true,
                last_call: Instant::now(),
                allowed_at: Instant::now(),
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn backdate_last_call(&self, peer: &[u8; 32], ago: Duration) {
        let mut grants = self
            .inner
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(grant) = grants.get_mut(peer) {
            grant.last_call = Instant::now().checked_sub(ago).unwrap_or_else(Instant::now);
        }
    }
}

impl HubInner {
    fn snapshot(&self, rev: u64) -> Live {
        let mut held: Vec<(Instant, String)> = self
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|g| (g.allowed_at, g.label.clone()))
            .collect();
        held.sort();
        let request = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .min_by_key(|(_, req)| req.asked_at)
            .map(|(id, req)| LiveRequest {
                id: id.clone(),
                label: req.label.clone(),
            });
        Live {
            rev,
            active: held.into_iter().map(|(_, label)| label).collect(),
            request,
        }
    }

    /// Sends a consent event stamped with the live state. The `rev` lock is held across the send,
    /// so events arrive in `rev` order. Callers hold neither `grants` nor `pending`.
    fn emit_live(&self, event: impl FnOnce(Live) -> ControlEvent) {
        let mut rev = self.live_rev.lock().unwrap_or_else(PoisonError::into_inner);
        *rev += 1;
        let live = self.snapshot(*rev);
        let _ = self.event_tx.send(AppEvent::Control(event(live)));
    }

    fn emit_ended(&self, label: String, reason: &str) {
        self.emit_live(|live| ControlEvent::Ended {
            label,
            reason: reason.to_string(),
            live,
        });
    }

    fn record_activity(
        &self,
        kind: impl Into<String>,
        by_agent: bool,
        sentence: impl Into<String>,
    ) -> u64 {
        let seq = {
            let mut act = self
                .activity
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            act.push(kind, by_agent, sentence)
        };
        self.activity_notify.notify_waiters();
        seq
    }

    fn prune_grants_with<F: Fn(i32) -> bool>(&self, pid_alive: F) -> usize {
        let now = Instant::now();
        let mut ended: Vec<(String, &'static str)> = Vec::new();
        {
            let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
            grants.retain(|_, g| {
                if now.saturating_duration_since(g.last_call) >= self.idle_timeout {
                    ended.push((g.label.clone(), "timeout"));
                    false
                } else if g.pid > 0 && !pid_alive(g.pid) {
                    ended.push((g.label.clone(), "peer_exited"));
                    false
                } else {
                    true
                }
            });
        }
        let count = ended.len();
        for (label, reason) in ended {
            self.emit_ended(label, reason);
        }
        count
    }
}

pub fn format_mode_label(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "review" => "Review",
        "graph" => "Graph",
        _ => "Studio",
    }
}

pub fn format_state_line(state: &crate::state::AppState, level: Level) -> String {
    let kiosk_active = state.kiosk.is_active();
    let profiles = state.list_profiles();
    let profile_name = profiles
        .profiles
        .iter()
        .find(|p| p.id == profiles.active_profile_id)
        .map(|p| p.name.as_str())
        .unwrap_or(profiles.active_profile_id.as_str());
    let mut parts = vec![
        format!("Didactum {}", env!("CARGO_PKG_VERSION")),
        format!("profile \"{profile_name}\""),
    ];
    let view = state.control.current_view();
    let deck = state.cast.deck_state().filter(|d| d.slide_count > 0);
    if let Some(ref v) = view {
        parts.push(format_mode_label(&v.mode).to_string());
        if let Some(conv_title) = v
            .conversation_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("conversation \"{conv_title}\""));
        }
    }
    let showing_title = view
        .as_ref()
        .and_then(|v| v.title.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .or_else(|| state.control.current_showing().map(|s| s.title));
    let showing_version = view
        .as_ref()
        .and_then(|v| v.version)
        .or_else(|| state.control.current_showing().map(|s| s.version));
    let slide_pair = deck
        .map(|d| (d.slide_index + 1, d.slide_count))
        .or_else(|| {
            view.as_ref().and_then(|v| match (v.slide, v.slide_count) {
                (Some(s), Some(c)) if c > 0 => Some((s as usize, c as usize)),
                _ => None,
            })
        });

    if let Some(title) = showing_title {
        let mut seg = format!("showing \"{title}\" v{}", showing_version.unwrap_or(1));
        if let Some((s, c)) = slide_pair {
            seg.push_str(&format!(" slide {s}/{c}"));
        }
        parts.push(seg);
    } else if let Some((s, c)) = slide_pair {
        parts.push(format!("slide {s}/{c}"));
    }
    if let Some(ref v) = view {
        let tutor_busy = v.busy || state.control.turn_running();
        parts.push(format!("tutor {}", if tutor_busy { "working" } else { "idle" }));
    }
    parts.push(format!("kiosk {}", if kiosk_active { "on" } else { "off" }));
    parts.push(format!("you: {}", level.state_label()));
    parts.join(" · ")
}

fn has_clipped_state(line: &str) -> bool {
    let Some(open) = line.rfind('(') else {
        return false;
    };
    let Some(close_rel) = line[open + 1..].find(')') else {
        return false;
    };
    line[open + 1..open + 1 + close_rel]
        .split(',')
        .any(|tok| tok.trim() == "clipped")
}

fn extract_quoted_outline_text(line: &str) -> Option<&str> {
    let start = line.find('"')? + 1;
    let rest = &line[start..];
    let end = rest.rfind('"')?;
    let text = rest[..end].trim();
    (!text.is_empty()).then_some(text)
}

fn summarize_outline_for_receipt(val: &Value) -> (u32, String) {
    let Some(lines) = val.get("lines").and_then(Value::as_array) else {
        return (0, String::new());
    };
    let mut clipped = 0u32;
    let mut text = String::new();
    for line in lines.iter().filter_map(Value::as_str) {
        if has_clipped_state(line) {
            clipped = clipped.saturating_add(1);
        }
        if text.chars().count() < RENDER_FIRST_TEXT_MAX_CHARS {
            if let Some(snippet) = extract_quoted_outline_text(line) {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(snippet);
            }
        }
    }
    let first_text: String = text.chars().take(RENDER_FIRST_TEXT_MAX_CHARS).collect();
    (clipped, first_text)
}

fn choice_label(index: usize) -> String {
    if index < 26 {
        ((b'A' + index as u8) as char).to_string()
    } else {
        (index + 1).to_string()
    }
}

fn format_explainer_action_sentence(name: &str, payload: &Value) -> String {
    match name {
        "quiz_submit" => {
            let correct = payload
                .get("correctCount")
                .or_else(|| payload.get("correct_count"))
                .and_then(Value::as_i64);
            let total = payload
                .get("totalCount")
                .or_else(|| payload.get("total_count"))
                .and_then(Value::as_i64);
            match (correct, total) {
                (Some(c), Some(t)) => format!("answered quiz ({c}/{t})"),
                _ => "answered quiz".to_string(),
            }
        }
        "flashcard_rate" => {
            let rating = payload
                .get("rating")
                .and_then(Value::as_str)
                .unwrap_or("good");
            format!("rated card {rating}")
        }
        "flashcard_flip" => {
            let card = payload
                .get("index")
                .or_else(|| payload.get("card"))
                .and_then(Value::as_u64)
                .map(|n| n + 1);
            match card {
                Some(n) => format!("flipped card {n}"),
                None => "flipped card".to_string(),
            }
        }
        "step_complete" => {
            if let Some(step) = payload.get("step").and_then(Value::as_i64) {
                format!("completed step {step}")
            } else {
                "completed step".to_string()
            }
        }
        "ask_tutor" => "asked the tutor".to_string(),
        other => format!("did {other}"),
    }
}

fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        #[allow(unsafe_code)]
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Sanitizes an agent label to letters, digits, space, `.` and `-`, max 40 chars.
pub fn sanitize_label_text(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, '.' | '-') {
            out.push(ch);
            prev_space = false;
        } else if ch.is_whitespace() && !prev_space {
            out.push(' ');
            prev_space = true;
        }
        if out.chars().count() >= MAX_LABEL_CHARS {
            break;
        }
    }
    out.trim().chars().take(MAX_LABEL_CHARS).collect()
}

fn parent_process_name(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    #[cfg(unix)]
    {
        let ppid_out = std::process::Command::new("/bin/ps")
            .args(["-o", "ppid=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let ppid = String::from_utf8_lossy(&ppid_out.stdout)
            .trim()
            .parse::<i32>()
            .ok()?;
        if ppid <= 0 {
            return None;
        }
        let comm_out = std::process::Command::new("/bin/ps")
            .args(["-o", "comm=", "-p", &ppid.to_string()])
            .output()
            .ok()?;
        let comm = String::from_utf8_lossy(&comm_out.stdout).trim().to_string();
        let base = Path::new(&comm)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&comm);
        let cleaned = sanitize_label_text(base);
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Resolves the titlebar label for a peer: sanitized MCP client name, falling back to
/// the parent process name (and finally `"Agent"`).
pub fn sanitize_client_label(client: Option<&str>, peer_pid: i32) -> String {
    if let Some(raw) = client {
        let cleaned = sanitize_label_text(raw);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    parent_process_name(peer_pid).unwrap_or_else(|| "Agent".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hub_level_respects_reach_cap_and_kiosk_and_clears_click_grants() {
        let hub = ControlHub::with_env_full(false);
        let peer = [7u8; 32];

        // Ungranted peer: tutor reach for See, refused for Act.
        assert_eq!(hub.level(&peer, Verb::See, false, None), Ok(Level::Tutor));
        assert_eq!(
            hub.level(&peer, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );

        // Click grant unlocks Full control; reach_cap Tutor lowers it and blocks Act.
        hub.insert_click_grant(peer, "Claude Desktop");
        assert_eq!(hub.active_grant_labels(), vec!["Claude Desktop".to_string()]);
        assert_eq!(hub.level(&peer, Verb::See, false, None), Ok(Level::Full));
        assert_eq!(
            hub.level(&peer, Verb::See, false, Some(Level::Tutor)),
            Ok(Level::Tutor)
        );
        assert_eq!(
            hub.level(&peer, Verb::Act, false, Some(Level::Tutor)),
            Err(Refusal::NeedsAllow)
        );
        assert_eq!(hub.level(&peer, Verb::Act, false, None), Ok(Level::Full));

        // Held command refused while click-grant is live.
        let err = hub
            .on_command("purge_explainer", &json!({}))
            .expect_err("held command must be refused");
        assert_eq!(err.message, "control_held");

        // kiosk_enable is never held and clears click grants.
        hub.on_command("kiosk_enable", &json!({}))
            .expect("kiosk_enable must succeed and clear click grants");
        assert!(hub.active_grant_labels().is_empty());
        assert_eq!(
            hub.level(&peer, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );

        // profiles_switch also clears click grants.
        hub.insert_click_grant(peer, "Claude Code");
        hub.on_command("profiles_switch", &json!({}))
            .expect("profiles_switch must succeed and clear click grants");
        assert!(hub.active_grant_labels().is_empty());
    }

    #[test]
    fn learner_is_active_ignores_the_allow_click_but_not_later_input() {
        let since = Some(Duration::from_millis(300));
        // The Allow click came before `decide()`, so it is older than the grant.
        assert!(!learner_is_active(0.4, since));
        assert!(learner_is_active(0.1, since));
        // No grant (env_full): the plain 1.5 s rule.
        assert!(learner_is_active(0.4, None));
        assert!(!learner_is_active(1.6, None));
    }

    #[tokio::test]
    async fn live_keeps_the_holder_while_a_second_peer_comes_and_goes() {
        let hub = Arc::new(ControlHub::with_env_full(false));
        let pid = std::process::id() as i32;
        hub.insert_click_grant([1; 32], "Claude Code");
        let mut rx = hub.subscribe_events();

        let ask = |hub: Arc<ControlHub>| async move {
            hub.request([2; 32], pid, "Claude Code".to_string(), false)
                .await
        };
        let first = tokio::spawn(ask(Arc::clone(&hub)));
        let (id, rev) = match rx.recv().await.expect("request event") {
            AppEvent::Control(ControlEvent::Request { id, live, .. }) => (id, live.rev),
            other => panic!("expected ControlEvent::Request, got {other:?}"),
        };
        // A second call from the same pending peer joins the prompt.
        let joined = tokio::spawn(ask(Arc::clone(&hub)));
        tokio::task::yield_now().await;
        assert_eq!(hub.live().request.map(|r| r.id), Some(id.clone()));

        assert!(hub.decide(&id, false, false));
        match rx.recv().await.expect("ended event") {
            AppEvent::Control(ControlEvent::Ended { live, .. }) => {
                assert!(live.rev > rev);
                assert_eq!(live.active, vec!["Claude Code".to_string()]);
                assert_eq!(live.request, None);
            }
            other => panic!("expected ControlEvent::Ended, got {other:?}"),
        }
        assert_eq!(first.await.expect("join"), Err(Refusal::Declined));
        assert_eq!(joined.await.expect("join"), Err(Refusal::Declined));
    }

    #[test]
    fn sanitize_client_label_restricts_chars_and_length() {
        assert_eq!(
            sanitize_label_text("  Claude   Desktop!@# (v2.1-beta)  "),
            "Claude Desktop v2.1-beta"
        );
        let long = "A".repeat(80);
        assert_eq!(sanitize_label_text(&long).chars().count(), 40);
        assert_eq!(sanitize_label_text("!!!///"), "");
    }

    #[tokio::test]
    async fn test_grant_ends_on_kiosk_and_peer_exit() {
        let hub = Arc::new(ControlHub::with_env_full(false));
        let mut rx = hub.subscribe_events();
        let peer_a = [1u8; 32];
        let self_pid = std::process::id() as i32;

        // 1. Grant via request + decide emits Request then Granted.
        let hub_req = Arc::clone(&hub);
        let req_task = tokio::spawn(async move {
            hub_req
                .request(peer_a, self_pid, "Claude Desktop".to_string(), false)
                .await
        });

        let req_id = match rx.recv().await.expect("receive request event") {
            AppEvent::Control(ControlEvent::Request { id, label, .. }) => {
                assert_eq!(label, "Claude Desktop");
                assert_eq!(id.len(), 32);
                id
            }
            other => panic!("expected ControlEvent::Request, got {other:?}"),
        };
        assert!(hub.decide(&req_id, true, false));
        req_task.await.expect("request join").expect("request allowed");
        assert_eq!(
            hub.level(&peer_a, Verb::Act, false, None),
            Ok(Level::Full)
        );
        match rx.recv().await.expect("receive granted event") {
            AppEvent::Control(ControlEvent::Granted { label, .. }) => {
                assert_eq!(label, "Claude Desktop");
            }
            other => panic!("expected ControlEvent::Granted, got {other:?}"),
        }

        // 2. Kiosk turns on: grant ends immediately and emits Ended { reason: "kiosk" }.
        hub.on_command("kiosk_enable", &json!({}))
            .expect("kiosk_enable must succeed");
        assert!(hub.active_grant_labels().is_empty());
        assert_eq!(
            hub.level(&peer_a, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );
        match rx.recv().await.expect("receive kiosk ended event") {
            AppEvent::Control(ControlEvent::Ended { label, reason, .. }) => {
                assert_eq!(label, "Claude Desktop");
                assert_eq!(reason, "kiosk");
            }
            other => panic!("expected ControlEvent::Ended(kiosk), got {other:?}"),
        }

        // 3. Peer process exits: prune_grants detects dead PID via kill(pid, 0) and ends grant.
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn short-lived peer");
        let child_pid = child.id() as i32;
        let _ = child.wait().expect("reap short-lived peer");

        let peer_b = [2u8; 32];
        hub.insert_click_grant_with_pid(peer_b, child_pid, "Claude Code");
        assert_eq!(
            hub.level(&peer_b, Verb::Act, false, None),
            Ok(Level::Full)
        );
        assert_eq!(hub.prune_grants(), 1);
        assert!(hub.active_grant_labels().is_empty());
        assert_eq!(
            hub.level(&peer_b, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );
        match rx.recv().await.expect("receive peer_exited ended event") {
            AppEvent::Control(ControlEvent::Ended { label, reason, .. }) => {
                assert_eq!(label, "Claude Code");
                assert_eq!(reason, "peer_exited");
            }
            other => panic!("expected ControlEvent::Ended(peer_exited), got {other:?}"),
        }

        // 4. 15-minute idle expiry (S4): backdated last_call expires the grant.
        let peer_c = [3u8; 32];
        hub.insert_click_grant_with_pid(peer_c, self_pid, "Idle Agent");
        hub.backdate_last_call(&peer_c, GRANT_IDLE_TIMEOUT + Duration::from_secs(1));
        assert_eq!(
            hub.level(&peer_c, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );
        assert!(hub.active_grant_labels().is_empty());
        match rx.recv().await.expect("receive timeout ended event") {
            AppEvent::Control(ControlEvent::Ended { label, reason, .. }) => {
                assert_eq!(label, "Idle Agent");
                assert_eq!(reason, "timeout");
            }
            other => panic!("expected ControlEvent::Ended(timeout), got {other:?}"),
        }

        // 5. Declining a pending request returns Refusal::Declined.
        let hub_decline = Arc::clone(&hub);
        let decline_task = tokio::spawn(async move {
            hub_decline
                .request(peer_c, self_pid, "Declined Agent".to_string(), false)
                .await
        });
        let decline_id = match rx.recv().await.expect("receive request event") {
            AppEvent::Control(ControlEvent::Request { id, .. }) => id,
            other => panic!("expected ControlEvent::Request, got {other:?}"),
        };
        assert!(hub.decide(&decline_id, false, false));
        assert_eq!(
            decline_task.await.expect("decline join"),
            Err(Refusal::Declined)
        );
    }

    #[tokio::test]
    async fn test_render_receipt() {
        let hub = Arc::new(ControlHub::with_env_full(false));

        // 0. Without a desktop window or external event subscriber, `can_render()` is false;
        //    once a UI/SSE subscriber attaches, `can_render()` is true unless outside Studio.
        assert!(!hub.can_render());
        let _ui_sub = hub.subscribe_events();
        assert!(hub.can_render());
        hub.update_view(
            ControlView {
                mode: "review".to_string(),
                ..Default::default()
            },
            false,
        );
        assert!(!hub.can_render());
        hub.update_view(
            ControlView {
                mode: "studio".to_string(),
                ..Default::default()
            },
            false,
        );
        assert!(hub.can_render());

        // 1. Telemetry from another page/version or without id/version is ignored;
        //    real web handshake order (`renderMs` then buffered `kitFaultKind`) for the matching
        //    `(explainerId, version)` resolves `ok: false`.
        let hub_web = Arc::clone(&hub);
        tokio::spawn(async move {
            let _ = hub_web.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "renderMs": 12,
                }),
            );
            let _ = hub_web.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "explainerId": "other-exp",
                    "version": 1,
                    "renderMs": 15,
                }),
            );
            let _ = hub_web.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "explainerId": "exp-1",
                    "version": 2,
                    "renderMs": 18,
                }),
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = hub_web.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "explainerId": "exp-1",
                    "version": 1,
                    "renderMs": 28,
                }),
            );
            tokio::time::sleep(Duration::from_millis(35)).await;
            let _ = hub_web.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "explainerId": "exp-1",
                    "version": 1,
                    "kitFaultKind": "type_error",
                }),
            );
        });
        let web_order_receipt = hub
            .await_render("exp-1", 1, Duration::from_millis(450))
            .await
            .expect("web-order fault receipt must resolve");
        assert!(
            !web_order_receipt.ok,
            "load-time fault arriving after renderMs must not report ok=true"
        );
        assert_eq!(web_order_receipt.fault.as_deref(), Some("type_error"));
        assert_eq!(web_order_receipt.clipped, 0);

        // 2. A fault arriving alone also yields ok=false immediately.
        hub.on_command(
            "telemetry_record_explainer",
            &json!({
                "explainerKind": "lesson",
                "explainerId": "exp-1",
                "version": 3,
                "kitFaultKind": "reference_error",
            }),
        )
        .expect("record fault telemetry");
        let fault_receipt = hub
            .await_render("exp-1", 3, Duration::from_millis(100))
            .await
            .expect("fault receipt must resolve");
        assert!(!fault_receipt.ok);
        assert_eq!(fault_receipt.fault.as_deref(), Some("reference_error"));

        // 3. A clean render telemetry with no following fault resolves ok=true.
        let hub_bg = Arc::clone(&hub);
        tokio::spawn(async move {
            // Faults of another page, another version and an unnamed page must not be taken.
            for page in [
                json!({ "explainerId": "other-exp", "version": 4 }),
                json!({ "explainerId": "exp-1", "version": 5 }),
                json!({}),
            ] {
                let mut fault = page;
                fault["explainerKind"] = json!("lesson");
                fault["kitFaultKind"] = json!("type_error");
                let _ = hub_bg.on_command("telemetry_record_explainer", &fault);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = hub_bg.on_command(
                "telemetry_record_explainer",
                &json!({
                    "explainerKind": "lesson",
                    "explainerId": "exp-1",
                    "version": 4,
                    "renderMs": 42,
                }),
            );
        });
        let ok_receipt = hub
            .await_render("exp-1", 4, Duration::from_millis(450))
            .await
            .expect("ok receipt must resolve");
        assert!(ok_receipt.ok);
        assert_eq!(ok_receipt.fault, None);

        // 4. Nothing recorded for this page within the window yields None (even though `other-exp`
        //    and `exp-1` v2 are still queued).
        let none_receipt = hub
            .await_render("exp-2", 1, Duration::from_millis(40))
            .await;
        assert_eq!(none_receipt, None);

        // 5. Outline helper counts clipped lines and caps first_text at 400 chars.
        let (clipped, first_text) = summarize_outline_for_receipt(&json!({
            "lines": [
                "s1 heading \"Photosynthesis\"",
                "s2 button \"Submit\" (clipped)",
                "s3 text \"Chloroplasts absorb light\" (disabled, clipped)"
            ]
        }));
        assert_eq!(clipped, 2);
        assert_eq!(first_text, "Photosynthesis Submit Chloroplasts absorb light");
    }

    #[test]
    fn test_quiz_progress_picks_newest_quiz_on_page() {
        let hub = ControlHub::with_env_full(false);
        hub.update_view(
            ControlView {
                mode: "studio".to_string(),
                explainer_id: Some("exp-two-quizzes".to_string()),
                title: Some("Two Quizzes".to_string()),
                version: Some(1),
                ..Default::default()
            },
            false,
        );

        // First quiz touched: 1 of 3 answered.
        hub.on_command(
            "explainer_store_patch",
            &json!({
                "explainerId": "exp-two-quizzes",
                "changes": [["quiz-a", [[0], [], []]]],
            }),
        )
        .expect("quiz-a update");
        let v1 = hub.current_view().expect("view 1");
        assert_eq!((v1.answered, v1.total), (Some(1), Some(3)));

        // Second quiz touched later: 2 of 5 answered -> must take the newest quiz.
        hub.on_command(
            "explainer_store_patch",
            &json!({
                "explainerId": "exp-two-quizzes",
                "changes": [["quiz-b", [[1], [0], [], [], []]]],
            }),
        )
        .expect("quiz-b update");
        let v2 = hub.current_view().expect("view 2");
        assert_eq!((v2.answered, v2.total), (Some(2), Some(5)));

        // Returning to quiz-a makes quiz-a the newest again: 2 of 3 answered.
        hub.on_command(
            "explainer_store_patch",
            &json!({
                "explainerId": "exp-two-quizzes",
                "changes": [["quiz-a", [[0], [2], []]]],
            }),
        )
        .expect("quiz-a second update");
        let v3 = hub.current_view().expect("view 3");
        assert_eq!((v3.answered, v3.total), (Some(2), Some(3)));
    }
}
