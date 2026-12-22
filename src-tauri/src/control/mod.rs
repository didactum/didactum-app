//! App-owned control hub: decides each peer's level and enforces S1–S10.

pub mod native;
pub mod policy;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use protocol::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, oneshot};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlEvent {
    Request {
        id: String,
        label: String,
    },
    Granted {
        label: String,
    },
    Ended {
        label: String,
        reason: String,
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
}

struct PendingRequest {
    peer: [u8; 32],
    pid: i32,
    label: String,
    tx: oneshot::Sender<Result<(), Refusal>>,
}

struct HubInner {
    grants: Mutex<HashMap<[u8; 32], Grant>>,
    pending: Mutex<HashMap<String, PendingRequest>>,
    show_waiters: Mutex<HashMap<String, oneshot::Sender<ControlReply>>>,
    showing: Mutex<Option<ShowingSummary>>,
    event_tx: broadcast::Sender<AppEvent>,
    env_full: bool,
    idle_timeout: Duration,
    reaper_running: AtomicBool,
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
        Self {
            inner: Arc::new(HubInner {
                grants: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                show_waiters: Mutex::new(HashMap::new()),
                showing: Mutex::new(None),
                event_tx,
                env_full,
                idle_timeout: GRANT_IDLE_TIMEOUT,
                reaper_running: AtomicBool::new(false),
            }),
        }
    }

    pub fn with_env_full(env_full: bool) -> Self {
        let (event_tx, _) = broadcast::channel(64);
        Self::with_env_full_and_events(env_full, event_tx)
    }

    pub fn with_env_full_and_events(
        env_full: bool,
        event_tx: broadcast::Sender<AppEvent>,
    ) -> Self {
        Self {
            inner: Arc::new(HubInner {
                grants: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                show_waiters: Mutex::new(HashMap::new()),
                showing: Mutex::new(None),
                event_tx,
                env_full,
                idle_timeout: GRANT_IDLE_TIMEOUT,
                reaper_running: AtomicBool::new(false),
            }),
        }
    }

    pub fn env_full(&self) -> bool {
        self.inner.env_full
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<AppEvent> {
        self.inner.event_tx.subscribe()
    }

    pub fn emit_control(&self, event: ControlEvent) {
        let _ = self.inner.event_tx.send(AppEvent::Control(event));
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
        }

        if let Some(target_slide) = req.slide {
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
            self.emit_control(ControlEvent::Ended {
                label,
                reason: "timeout".to_string(),
            });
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
        {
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
                let removed = grants.remove(&peer);
                if let Some(g) = removed {
                    let _ = self.inner.event_tx.send(AppEvent::Control(ControlEvent::Ended {
                        label: g.label,
                        reason: "timeout".to_string(),
                    }));
                }
            }
        }

        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel::<Result<(), Refusal>>();
        {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pending.insert(
                id.clone(),
                PendingRequest {
                    peer,
                    pid,
                    label: label.clone(),
                    tx,
                },
            );
        }
        self.emit_control(ControlEvent::Request {
            id: id.clone(),
            label: label.clone(),
        });

        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_closed)) => {
                self.remove_pending_quietly(&id);
                Err(Refusal::Declined)
            }
            Err(_elapsed) => {
                let removed = self.remove_pending_quietly(&id);
                if removed {
                    self.emit_control(ControlEvent::Ended {
                        label,
                        reason: "timeout".to_string(),
                    });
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
                    },
                );
            }
            self.ensure_reaper();
            self.emit_control(ControlEvent::Granted { label: req.label });
            let _ = req.tx.send(Ok(()));
        } else {
            let (refusal, reason) = if kiosk_active {
                (Refusal::Kiosk, "kiosk")
            } else {
                (Refusal::Declined, "declined")
            };
            self.emit_control(ControlEvent::Ended {
                label: req.label,
                reason: reason.to_string(),
            });
            let _ = req.tx.send(Err(refusal));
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
            self.emit_control(ControlEvent::Ended {
                label,
                reason: reason.to_string(),
            });
        }
        for req in pending_reqs {
            let label = req.label.clone();
            let _ = req.tx.send(Err(pending_refusal));
            self.emit_control(ControlEvent::Ended {
                label,
                reason: reason.to_string(),
            });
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
        Ok(())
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
            let _ = self.event_tx.send(AppEvent::Control(ControlEvent::Ended {
                label,
                reason: reason.to_string(),
            }));
        }
        count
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
            AppEvent::Control(ControlEvent::Request { id, label }) => {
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
            AppEvent::Control(ControlEvent::Granted { label }) => {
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
            AppEvent::Control(ControlEvent::Ended { label, reason }) => {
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
            AppEvent::Control(ControlEvent::Ended { label, reason }) => {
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
            AppEvent::Control(ControlEvent::Ended { label, reason }) => {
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
}
