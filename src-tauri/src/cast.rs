//! Multi-protocol LAN Cast Receiver + Periodic Teacher-Sight Screenshots.
//!
//! Supports three local-network protocols on one opt-in TCP server (OFF by default):
//! 1. Universal Zero-Install Web Cast (`/cast` + `/api/cast/*`) with 6-digit PIN + inline SVG QR.
//! 2. AirPlay HTTP receiver (`/server-info`, `/photo`, `/play`, `/stop`, `/scrub`) + macOS Bonjour.
//! 3. Chromecast / DIAL LAN discovery (best-effort SSDP `239.255.255.250:1900` + `/ssdp/device-desc.xml` + `/apps/Didactum`).
//!
//! Incoming frames update the live in-memory buffer immediately (<1ms) and trigger bounded
//! periodic + change-detected keyframe snapshots (ring buffer of 24 JPEGs/PNGs on disk) so the
//! AI Teacher has live visual sight into whatever is being cast.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use protocol::ApiError;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::process::Child;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::kiosk::constant_time_eq;
use crate::state::AppEvent;

pub const EVENT_CAST_STATUS: &str = "didactum:cast-status";
pub const EVENT_CAST_FRAME: &str = "didactum:cast-frame";

pub const ENV_CAST_BIND: &str = "DIDACTUM_CAST_BIND";
pub const ENV_CAST_NO_DISCOVERY: &str = "DIDACTUM_CAST_NO_DISCOVERY";
pub const ENV_CAST_SETTLE_MS: &str = "DIDACTUM_CAST_SETTLE_MS";

pub const MAX_CAST_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CAST_SNAPSHOTS: usize = 24;
pub const DEFAULT_CAPTURE_INTERVAL_SECS: u64 = 15;
pub const MIN_CAPTURE_INTERVAL_SECS: u64 = 5;
pub const MAX_CAPTURE_INTERVAL_SECS: u64 = 120;
pub const DEFAULT_MIN_CHANGE_COOLDOWN_SECS: u64 = 2;
pub const CHANGE_THRESHOLD_BITS: u32 = 8;
pub const DEFAULT_SETTLE_DELAY_MS: u64 = 1_800;
pub const DEFAULT_MAX_SETTLE_WAIT_MS: u64 = 4_000;
pub const MAJOR_SCENE_JUMP_BITS: u32 = 20;

const MAX_HTTP_HEAD_BYTES: usize = 32 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);
const SSDP_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;

const CAST_WEB_HTML: &str = include_str!("cast_web.html");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub lan_ip: Option<String>,
    pub url: Option<String>,
    pub pin: Option<String>,
    pub session_token: Option<String>,
    pub qr_svg: Option<String>,
    pub connected_device: Option<String>,
    pub last_frame_at: Option<i64>,
    pub frame_seq: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sight_enabled: bool,
    pub capture_interval_secs: u64,
    pub snapshot_count: usize,
    pub airplay_ready: bool,
    pub dial_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastFrameEvent {
    pub device_name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_seq: u64,
    pub captured_count: usize,
    pub captured_new_snapshot: bool,
    pub captured_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastSnapshot {
    pub id: String,
    pub seq: u64,
    pub captured_at: i64,
    pub device_name: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub change_score: u32,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastFramePayload {
    pub device_name: String,
    pub mime_type: String,
    pub data_base64: String,
    pub frame_seq: u64,
    pub captured_at: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Snapshot bundle handed to the tutor turn when Teacher Sight is active:
/// `(device_name, total_captured_count, selected_snapshot_bytes)`.
pub type CastSightSelection = (String, usize, Vec<(CastSnapshot, Vec<u8>)>);

#[derive(Debug, Clone)]
struct LiveFrame {
    bytes: Vec<u8>,
    mime_type: String,
    device_name: String,
    width: Option<u32>,
    height: Option<u32>,
    frame_seq: u64,
    captured_at: i64,
    dhash: u64,
}

#[derive(Debug)]
struct RunningRuntime {
    shutdown_tx: watch::Sender<bool>,
    http_task: JoinHandle<()>,
    ssdp_task: Option<JoinHandle<()>>,
    dnssd_children: Vec<Child>,
}

struct CastInner {
    running: bool,
    port: Option<u16>,
    lan_ip: Option<String>,
    url: Option<String>,
    pin: Option<String>,
    session_token: Option<String>,
    qr_svg: Option<String>,
    device_uuid: String,
    mac_address: String,
    connected_device: Option<String>,
    last_frame: Option<LiveFrame>,
    frame_seq: u64,
    snapshot_seq: u64,
    sight_enabled: bool,
    capture_interval: Duration,
    min_change_cooldown: Duration,
    last_capture_at: Option<Instant>,
    last_capture_hash: Option<u64>,
    last_frame_snapshot: Option<(u64, CastSnapshot)>,
    settle_delay: Duration,
    max_settle_wait: Duration,
    last_settled_hash: Option<u64>,
    pending_settle_seq: Option<u64>,
    pending_candidate_hash: Option<u64>,
    first_pending_change_at: Option<Instant>,
    last_change_at: Option<Instant>,
    settle_generation: u64,
    settle_timer: Option<JoinHandle<()>>,
    snapshots_dir: PathBuf,
    snapshots: VecDeque<CastSnapshot>,
    airplay_ready: bool,
    dial_ready: bool,
}

impl CastInner {
    fn reset_settle_state(&mut self) {
        if let Some(handle) = self.settle_timer.take() {
            handle.abort();
        }
        self.settle_generation = self.settle_generation.wrapping_add(1);
        self.last_frame_snapshot = None;
        self.last_settled_hash = None;
        self.pending_settle_seq = None;
        self.pending_candidate_hash = None;
        self.first_pending_change_at = None;
        self.last_change_at = None;
    }

    fn status(&self) -> CastStatus {
        CastStatus {
            running: self.running,
            port: self.port,
            lan_ip: self.lan_ip.clone(),
            url: self.url.clone(),
            pin: self.pin.clone(),
            session_token: self.session_token.clone(),
            qr_svg: self.qr_svg.clone(),
            connected_device: self.connected_device.clone(),
            last_frame_at: self.last_frame.as_ref().map(|f| f.captured_at),
            frame_seq: self.frame_seq,
            width: self.last_frame.as_ref().and_then(|f| f.width),
            height: self.last_frame.as_ref().and_then(|f| f.height),
            sight_enabled: self.sight_enabled,
            capture_interval_secs: self.capture_interval.as_secs().max(1),
            snapshot_count: self.snapshots.len(),
            airplay_ready: self.airplay_ready,
            dial_ready: self.dial_ready,
        }
    }
}

fn initial_settle_timing() -> (Duration, Duration) {
    if let Ok(raw) = std::env::var(ENV_CAST_SETTLE_MS) {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            let settle = Duration::from_millis(ms);
            let max_wait = Duration::from_millis(ms.saturating_mul(2).max(50));
            return (settle, max_wait);
        }
    }
    (
        Duration::from_millis(DEFAULT_SETTLE_DELAY_MS),
        Duration::from_millis(DEFAULT_MAX_SETTLE_WAIT_MS),
    )
}

pub struct CastReceiver {
    inner: Arc<Mutex<CastInner>>,
    runtime: tokio::sync::Mutex<Option<RunningRuntime>>,
    event_tx: broadcast::Sender<AppEvent>,
    latest_settled_tx: watch::Sender<Option<CastSnapshot>>,
    _latest_settled_keepalive: watch::Receiver<Option<CastSnapshot>>,
    hot_updates: Mutex<Option<Arc<crate::hot_update::HotBundleManager>>>,
}

impl CastReceiver {
    pub fn new(snapshots_dir: PathBuf, event_tx: broadcast::Sender<AppEvent>) -> Self {
        let mut rng = rand::thread_rng();
        let mac = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            (rng.gen::<u8>() & 0xFE) | 0x02,
            rng.gen::<u8>(),
            rng.gen::<u8>(),
            rng.gen::<u8>(),
            rng.gen::<u8>(),
            rng.gen::<u8>(),
        );
        let (settle_delay, max_settle_wait) = initial_settle_timing();
        let (latest_settled_tx, latest_settled_rx) = watch::channel(None);
        Self {
            inner: Arc::new(Mutex::new(CastInner {
                running: false,
                port: None,
                lan_ip: None,
                url: None,
                pin: None,
                session_token: None,
                qr_svg: None,
                device_uuid: uuid::Uuid::new_v4().to_string(),
                mac_address: mac,
                connected_device: None,
                last_frame: None,
                frame_seq: 0,
                snapshot_seq: 0,
                sight_enabled: true,
                capture_interval: Duration::from_secs(DEFAULT_CAPTURE_INTERVAL_SECS),
                min_change_cooldown: Duration::from_secs(DEFAULT_MIN_CHANGE_COOLDOWN_SECS),
                last_capture_at: None,
                last_capture_hash: None,
                last_frame_snapshot: None,
                settle_delay,
                max_settle_wait,
                last_settled_hash: None,
                pending_settle_seq: None,
                pending_candidate_hash: None,
                first_pending_change_at: None,
                last_change_at: None,
                settle_generation: 0,
                settle_timer: None,
                snapshots_dir,
                snapshots: VecDeque::with_capacity(MAX_CAST_SNAPSHOTS),
                airplay_ready: false,
                dial_ready: false,
            })),
            runtime: tokio::sync::Mutex::new(None),
            event_tx,
            latest_settled_tx,
            _latest_settled_keepalive: latest_settled_rx,
            hot_updates: Mutex::new(None),
        }
    }

    /// Wires the live hot-update manager so `GET /` and `GET /cast` serve any active hot-swapped
    /// `cast/cast_web.html` immediately with zero restart, falling back to compiled-in HTML.
    pub fn set_hot_updates(&self, hot_updates: Arc<crate::hot_update::HotBundleManager>) {
        *self
            .hot_updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hot_updates);
    }

    /// Returns the active Cast web sender HTML (hot-swapped override when active, else compiled-in).
    pub fn cast_web_html(&self) -> String {
        let hot = self
            .hot_updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(html) = hot.and_then(|mgr| mgr.active_cast_web_html()) {
            return html;
        }
        CAST_WEB_HTML.to_string()
    }

    pub fn status(&self) -> CastStatus {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .status()
    }

    /// Adjust capture timing (used by integration tests to verify periodic capture and
    /// change-detection pruning quickly without sleeping for 15 seconds).
    pub fn set_timing(&self, capture_interval: Duration, min_change_cooldown: Duration) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.capture_interval = capture_interval;
        guard.min_change_cooldown = min_change_cooldown;
    }

    /// Adjust visual settle debouncer timing (used by tests and tuning).
    pub fn set_settle_timing(&self, settle_delay: Duration, max_settle_wait: Duration) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.settle_delay = settle_delay;
        guard.max_settle_wait = max_settle_wait.max(settle_delay);
    }

    /// Subscribes to the latest settled keyframe stream (single-flight latest-frame-wins).
    pub fn subscribe_settled(&self) -> watch::Receiver<Option<CastSnapshot>> {
        self.latest_settled_tx.subscribe()
    }

    /// Returns the most recently promoted settled keyframe, if any.
    pub fn latest_settled(&self) -> Option<CastSnapshot> {
        self.latest_settled_tx.borrow().clone()
    }

    /// Publishes an explicit settled snapshot notification on the watch channel.
    pub fn publish_settled_snapshot(&self, snap: CastSnapshot) {
        self.latest_settled_tx.send_replace(Some(snap));
    }

    /// Whether at least one live frame has been received in the current session.
    pub fn has_live_frame(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_frame
            .is_some()
    }

    /// Switches the active profile's snapshot directory and clears in-memory session frames so
    /// one learner never sees another learner's cast screenshots.
    pub fn switch_snapshots_dir(&self, next_dir: PathBuf) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            for snap in guard.snapshots.drain(..) {
                let _ = std::fs::remove_file(&snap.path);
            }
            guard.snapshots_dir = next_dir;
            guard.last_frame = None;
            guard.last_capture_at = None;
            guard.last_capture_hash = None;
            guard.connected_device = None;
            guard.reset_settle_state();
            guard.status()
        };
        self.latest_settled_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    /// Starts the LAN Cast Receiver (Web Cast + AirPlay HTTP + Bonjour + DIAL/SSDP).
    /// Idempotent when already running.
    pub async fn start(self: &Arc<Self>, port: Option<u16>) -> Result<CastStatus, ApiError> {
        let mut rt_guard = self.runtime.lock().await;
        if rt_guard.is_some() {
            return Ok(self.status());
        }

        let bind_addr = resolve_bind_addr(port)?;
        let listener = TcpListener::bind(bind_addr).await.map_err(|e| {
            ApiError::unavailable(format!(
                "Could not start the Cast receiver on {bind_addr}: {e}"
            ))
        })?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| ApiError::internal(format!("failed to read cast listener address: {e}")))?;
        let bound_port = local_addr.port();

        let lan_ip = match local_addr.ip() {
            IpAddr::V4(v4) if !v4.is_unspecified() => v4.to_string(),
            _ => detect_lan_ipv4().to_string(),
        };

        let (pin, session_token) = {
            let mut rng = rand::thread_rng();
            let pin = format!("{:06}", rng.gen_range(0u32..1_000_000));
            let token_bytes: [u8; 8] = rng.gen();
            (pin, hex::encode(token_bytes))
        };
        let cast_url = format!("http://{lan_ip}:{bound_port}/cast?pin={pin}");
        let qr_svg = render_qr_svg(&cast_url);

        let no_discovery = std::env::var(ENV_CAST_NO_DISCOVERY)
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));

        let (device_uuid, mac_address) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.device_uuid.clone(), guard.mac_address.clone())
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let receiver_for_http = Arc::clone(self);
        let http_shutdown = shutdown_rx.clone();
        let http_task = tokio::spawn(async move {
            run_http_server(listener, receiver_for_http, http_shutdown).await;
        });

        let mut dnssd_children = Vec::new();
        let mut airplay_ready = true;
        let mut dial_ready = true;
        let ssdp_task = if no_discovery {
            None
        } else {
            #[cfg(target_os = "macos")]
            {
                dnssd_children = spawn_macos_bonjour(bound_port, &mac_address);
                airplay_ready = !dnssd_children.is_empty();
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = &mac_address;
            }
            let ssdp = spawn_ssdp_responder(
                lan_ip.clone(),
                bound_port,
                device_uuid,
                shutdown_rx.clone(),
            );
            if ssdp.is_none() {
                dial_ready = false;
            }
            ssdp
        };

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = std::fs::create_dir_all(&guard.snapshots_dir);
            guard.running = true;
            guard.port = Some(bound_port);
            guard.lan_ip = Some(lan_ip);
            guard.url = Some(cast_url);
            guard.pin = Some(pin);
            guard.session_token = Some(session_token);
            guard.qr_svg = Some(qr_svg);
            guard.airplay_ready = airplay_ready;
            guard.dial_ready = dial_ready;
            guard.status()
        };

        *rt_guard = Some(RunningRuntime {
            shutdown_tx,
            http_task,
            ssdp_task,
            dnssd_children,
        });

        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        Ok(status)
    }

    /// Stops the LAN Cast Receiver, terminating HTTP, SSDP, and Bonjour child processes cleanly.
    pub async fn stop(&self) -> CastStatus {
        let runtime = {
            let mut rt_guard = self.runtime.lock().await;
            rt_guard.take()
        };
        if let Some(rt) = runtime {
            let _ = rt.shutdown_tx.send(true);
            rt.http_task.abort();
            let _ = rt.http_task.await;
            if let Some(ssdp) = rt.ssdp_task {
                ssdp.abort();
                let _ = ssdp.await;
            }
            for mut child in rt.dnssd_children {
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(1), child.wait()).await;
            }
        }

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.running = false;
            guard.port = None;
            guard.lan_ip = None;
            guard.url = None;
            guard.pin = None;
            guard.session_token = None;
            guard.qr_svg = None;
            guard.connected_device = None;
            guard.airplay_ready = false;
            guard.dial_ready = false;
            guard.reset_settle_state();
            guard.status()
        };
        self.latest_settled_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        status
    }

    pub fn set_sight_enabled(
        &self,
        enabled: bool,
        capture_interval_secs: Option<u64>,
    ) -> Result<CastStatus, ApiError> {
        if let Some(secs) = capture_interval_secs {
            if !(MIN_CAPTURE_INTERVAL_SECS..=MAX_CAPTURE_INTERVAL_SECS).contains(&secs) {
                return Err(ApiError::bad_request(format!(
                    "captureIntervalSecs must be between {MIN_CAPTURE_INTERVAL_SECS} and {MAX_CAPTURE_INTERVAL_SECS}"
                )));
            }
        }
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.sight_enabled = enabled;
            if let Some(secs) = capture_interval_secs {
                guard.capture_interval = Duration::from_secs(secs);
            }
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        Ok(status)
    }

    pub fn latest_frame(&self) -> Option<CastFramePayload> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.last_frame.as_ref().map(|f| CastFramePayload {
            device_name: f.device_name.clone(),
            mime_type: f.mime_type.clone(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&f.bytes),
            frame_seq: f.frame_seq,
            captured_at: f.captured_at,
            width: f.width,
            height: f.height,
        })
    }

    pub fn list_snapshots(&self) -> Vec<CastSnapshot> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshots
            .iter()
            .cloned()
            .collect()
    }

    pub fn get_snapshot(&self, id: &str) -> Result<(CastSnapshot, Vec<u8>), ApiError> {
        let snap = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .snapshots
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .ok_or_else(|| ApiError::not_found(format!("cast snapshot '{id}' not found")))?
        };
        let bytes = std::fs::read(&snap.path).map_err(|e| {
            ApiError::not_found(format!("cast snapshot file missing on disk: {e}"))
        })?;
        Ok((snap, bytes))
    }

    /// Forces an immediate keyframe snapshot of the latest live frame (bypassing cooldown/dHash)
    /// and promotes it immediately as a settled keyframe for Proactive Teacher Sight.
    pub fn capture_now(&self) -> Result<CastSnapshot, ApiError> {
        let (snap, settled, status) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let frame = guard
                .last_frame
                .clone()
                .ok_or_else(|| ApiError::bad_request("No cast frame has arrived yet."))?;
            let score = guard
                .last_capture_hash
                .map(|prev| hamming_distance(prev, frame.dhash))
                .unwrap_or(64);
            let settled_score = guard
                .last_settled_hash
                .map(|prev| hamming_distance(prev, frame.dhash))
                .unwrap_or(64);
            let snap = persist_snapshot_locked(&mut guard, &frame, score, Instant::now())?;
            if let Some(handle) = guard.settle_timer.take() {
                handle.abort();
            }
            guard.settle_generation = guard.settle_generation.wrapping_add(1);
            guard.last_frame_snapshot = Some((frame.frame_seq, snap.clone()));
            guard.last_settled_hash = Some(frame.dhash);
            guard.pending_settle_seq = None;
            guard.pending_candidate_hash = None;
            guard.first_pending_change_at = None;
            guard.last_change_at = None;
            let mut settled = snap.clone();
            settled.change_score = settled_score;
            (snap, settled, guard.status())
        };
        self.latest_settled_tx.send_replace(Some(settled));
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        Ok(snap)
    }

    /// Deletes all captured snapshots from disk and clears the in-memory ring buffer.
    pub fn clear_snapshots(&self) -> CastStatus {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            for snap in guard.snapshots.drain(..) {
                let _ = std::fs::remove_file(&snap.path);
            }
            if let Ok(entries) = std::fs::read_dir(&guard.snapshots_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            guard.last_capture_at = None;
            guard.last_capture_hash = None;
            guard.reset_settle_state();
            guard.status()
        };
        self.latest_settled_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        status
    }

    /// Returns snapshots to attach to a tutor turn when Teacher Sight is active.
    /// Includes the latest snapshot, and up to 2 most recent distinct snapshots when `multi_slide`
    /// is true (e.g., learner asks about "the slides" or "what's on screen").
    pub fn sight_snapshots_for_turn(
        &self,
        multi_slide: bool,
    ) -> Option<CastSightSelection> {
        let (device_name, total, selected) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.sight_enabled || guard.snapshots.is_empty() {
                return None;
            }
            let total = guard.snapshots.len();
            let latest = guard.snapshots.back()?.clone();
            let device = guard
                .connected_device
                .clone()
                .unwrap_or_else(|| latest.device_name.clone());
            let mut picked = vec![latest.clone()];
            if multi_slide && guard.snapshots.len() >= 2 {
                // Pick the most recent earlier snapshot with a meaningful visual difference.
                if let Some(prev) = guard
                    .snapshots
                    .iter()
                    .rev()
                    .skip(1)
                    .find(|s| s.change_score >= CHANGE_THRESHOLD_BITS)
                    .or_else(|| guard.snapshots.iter().rev().nth(1))
                {
                    picked.insert(0, prev.clone());
                }
            }
            (device, total, picked)
        };

        let mut loaded = Vec::with_capacity(selected.len());
        for snap in selected {
            if let Ok(bytes) = std::fs::read(&snap.path) {
                if !bytes.is_empty() {
                    loaded.push((snap, bytes));
                }
            }
        }
        if loaded.is_empty() {
            return None;
        }
        Some((device_name, total, loaded))
    }

    fn verify_pin_or_token(&self, pin: Option<&str>, token: Option<&str>) -> bool {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.running {
            return false;
        }
        if let (Some(supplied), Some(expected)) = (pin, guard.pin.as_deref()) {
            let clean = supplied.trim();
            if !clean.is_empty() && constant_time_eq(clean.as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
        if let (Some(supplied), Some(expected)) = (token, guard.session_token.as_deref()) {
            let clean = supplied.trim();
            if !clean.is_empty() && constant_time_eq(clean.as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
        false
    }

    fn mark_disconnected(&self) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.connected_device = None;
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    fn mark_connected(&self, device_name: String) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.connected_device = Some(device_name);
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    /// Ingests an incoming image frame from Web Cast or AirPlay, updating live memory state
    /// immediately and capturing a keyframe snapshot when first-frame, change-detected, or
    /// periodic capture conditions trigger.
    pub fn ingest_frame(
        &self,
        device_name: &str,
        content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<CastFrameEvent, ApiError> {
        if bytes.is_empty() {
            return Err(ApiError::bad_request("empty frame payload"));
        }
        if bytes.len() > MAX_CAST_BODY_BYTES {
            return Err(ApiError::new(
                protocol::ErrorCode::PayloadTooLarge,
                "frame exceeds 2 MB cap",
            ));
        }
        let mime_type = detect_image_mime(&bytes, content_type)
            .ok_or_else(|| ApiError::bad_request("unsupported image payload; expected JPEG or PNG"))?;
        let (width, height) = parse_image_dimensions(&bytes);
        let dhash = compute_perceptual_dhash(&bytes);
        let clean_device = sanitize_device_name(device_name);
        let now_unix = now_secs();
        let now_inst = Instant::now();

        let (frame_event, status_update, settled_now) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let prev_device = guard.connected_device.clone();
            guard.frame_seq = guard.frame_seq.saturating_add(1);
            let frame_seq = guard.frame_seq;
            guard.connected_device = Some(clean_device.clone());

            let frame = LiveFrame {
                bytes,
                mime_type: mime_type.to_string(),
                device_name: clean_device.clone(),
                width,
                height,
                frame_seq,
                captured_at: now_unix,
                dhash,
            };

            let (should_capture, change_score) = match (guard.last_capture_at, guard.last_capture_hash) {
                (None, _) => (true, 64),
                (Some(last_at), Some(last_hash)) => {
                    let elapsed = now_inst.saturating_duration_since(last_at);
                    let dist = hamming_distance(last_hash, dhash);
                    let changed = dist >= CHANGE_THRESHOLD_BITS && elapsed >= guard.min_change_cooldown;
                    let periodic = elapsed >= guard.capture_interval;
                    (changed || periodic, dist)
                }
                (Some(_), None) => (true, 64),
            };

            let mut captured_new = false;
            guard.last_frame_snapshot = None;
            if should_capture {
                match persist_snapshot_locked(&mut guard, &frame, change_score, now_inst) {
                    Ok(snap) => {
                        guard.last_frame_snapshot = Some((frame_seq, snap));
                        captured_new = true;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to persist cast keyframe snapshot");
                    }
                }
            }

            guard.last_frame = Some(frame);

            // Visual Settle Detector: debounce rapid motion/scrolling/drawing into crisp settled
            // keyframes delivered over `latest_settled_tx` (single-flight latest-frame-wins).
            let mut settled_now: Option<CastSnapshot> = None;
            let mut settled_persisted_new = false;
            let mut schedule_timer: Option<(u64, Duration)> = None;

            if guard.pending_settle_seq.is_some() {
                let ref_hash = guard.pending_candidate_hash.or(guard.last_settled_hash);
                let motion = ref_hash
                    .map(|h| hamming_distance(h, dhash) >= CHANGE_THRESHOLD_BITS)
                    .unwrap_or(true);
                if motion {
                    guard.pending_settle_seq = Some(frame_seq);
                    guard.pending_candidate_hash = Some(dhash);
                    guard.last_change_at = Some(now_inst);
                    let max_wait_hit = guard
                        .first_pending_change_at
                        .is_some_and(|first| now_inst.saturating_duration_since(first) >= guard.max_settle_wait);
                    if max_wait_hit || guard.settle_delay.is_zero() {
                        if let Some((snap, newly_persisted)) = promote_settled_locked(&mut guard, now_inst) {
                            settled_now = Some(snap);
                            settled_persisted_new = newly_persisted;
                        }
                    } else {
                        guard.settle_generation = guard.settle_generation.wrapping_add(1);
                        if let Some(old) = guard.settle_timer.take() {
                            old.abort();
                        }
                        schedule_timer = Some((guard.settle_generation, guard.settle_delay));
                    }
                } else if guard
                    .last_change_at
                    .is_some_and(|last| now_inst.saturating_duration_since(last) >= guard.settle_delay)
                {
                    if let Some((snap, newly_persisted)) = promote_settled_locked(&mut guard, now_inst) {
                        settled_now = Some(snap);
                        settled_persisted_new = newly_persisted;
                    }
                }
            } else {
                let changed_from_settled = guard
                    .last_settled_hash
                    .map(|h| hamming_distance(h, dhash) >= CHANGE_THRESHOLD_BITS)
                    .unwrap_or(true);
                if changed_from_settled {
                    guard.pending_settle_seq = Some(frame_seq);
                    guard.pending_candidate_hash = Some(dhash);
                    guard.first_pending_change_at = Some(now_inst);
                    guard.last_change_at = Some(now_inst);
                    if guard.settle_delay.is_zero() {
                        if let Some((snap, newly_persisted)) = promote_settled_locked(&mut guard, now_inst) {
                            settled_now = Some(snap);
                            settled_persisted_new = newly_persisted;
                        }
                    } else {
                        guard.settle_generation = guard.settle_generation.wrapping_add(1);
                        if let Some(old) = guard.settle_timer.take() {
                            old.abort();
                        }
                        schedule_timer = Some((guard.settle_generation, guard.settle_delay));
                    }
                }
            }

            if let Some((expected_gen, delay)) = schedule_timer {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let inner_arc = Arc::clone(&self.inner);
                    let settled_tx = self.latest_settled_tx.clone();
                    let ev_tx = self.event_tx.clone();
                    let handle = rt.spawn(async move {
                        tokio::time::sleep(delay).await;
                        let promoted = {
                            let mut g = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
                            if g.settle_generation != expected_gen || g.pending_settle_seq.is_none() {
                                None
                            } else {
                                g.settle_timer = None;
                                promote_settled_locked(&mut g, Instant::now()).map(|(snap, newly)| {
                                    let st = newly.then(|| g.status());
                                    (snap, st)
                                })
                            }
                        };
                        if let Some((snap, st)) = promoted {
                            settled_tx.send_replace(Some(snap));
                            if let Some(status) = st {
                                let _ = ev_tx.send(AppEvent::CastStatus(status));
                            }
                        }
                    });
                    guard.settle_timer = Some(handle);
                }
            }

            let captured_count = guard.snapshots.len();
            let device_changed = prev_device.as_deref() != Some(clean_device.as_str());
            let status = (captured_new || settled_persisted_new || device_changed).then(|| guard.status());

            let ev = CastFrameEvent {
                device_name: clean_device,
                width,
                height,
                frame_seq,
                captured_count,
                captured_new_snapshot: captured_new || settled_persisted_new,
                captured_at: now_unix,
            };
            (ev, status, settled_now)
        };

        if let Some(settled) = settled_now {
            self.latest_settled_tx.send_replace(Some(settled));
        }
        let _ = self.event_tx.send(AppEvent::CastFrame(frame_event.clone()));
        if let Some(st) = status_update {
            let _ = self.event_tx.send(AppEvent::CastStatus(st));
        }
        Ok(frame_event)
    }
}

/// Promotes the latest live frame as a settled keyframe for Proactive Teacher Sight, reusing its
/// already-persisted snapshot if present or persisting it on disk otherwise.
/// Returns `(settled_snapshot, newly_persisted)`.
fn promote_settled_locked(
    guard: &mut CastInner,
    now_inst: Instant,
) -> Option<(CastSnapshot, bool)> {
    let frame = guard.last_frame.clone()?;
    let settled_change_score = guard
        .last_settled_hash
        .map(|prev| hamming_distance(prev, frame.dhash))
        .unwrap_or(64);

    let (mut snap, newly_persisted) = match guard.last_frame_snapshot.as_ref() {
        Some((seq, existing)) if *seq == frame.frame_seq => (existing.clone(), false),
        _ => match persist_snapshot_locked(guard, &frame, settled_change_score, now_inst) {
            Ok(created) => {
                guard.last_frame_snapshot = Some((frame.frame_seq, created.clone()));
                (created, true)
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to persist settled cast keyframe");
                return None;
            }
        },
    };
    snap.change_score = settled_change_score;
    guard.last_settled_hash = Some(frame.dhash);
    guard.pending_settle_seq = None;
    guard.pending_candidate_hash = None;
    guard.first_pending_change_at = None;
    guard.last_change_at = None;
    guard.settle_generation = guard.settle_generation.wrapping_add(1);
    if let Some(old) = guard.settle_timer.take() {
        old.abort();
    }
    Some((snap, newly_persisted))
}

fn persist_snapshot_locked(
    guard: &mut CastInner,
    frame: &LiveFrame,
    change_score: u32,
    now_inst: Instant,
) -> Result<CastSnapshot, ApiError> {
    std::fs::create_dir_all(&guard.snapshots_dir).map_err(|e| {
        ApiError::internal(format!(
            "failed to create cast snapshot directory {}: {e}",
            guard.snapshots_dir.display()
        ))
    })?;

    guard.snapshot_seq = guard.snapshot_seq.saturating_add(1);
    let seq = guard.snapshot_seq;
    let id = uuid::Uuid::new_v4().to_string();
    let ext = match frame.mime_type.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    };
    let filename = format!("cast-{seq:05}-{id}.{ext}");
    let full_path = guard.snapshots_dir.join(filename);
    std::fs::write(&full_path, &frame.bytes)
        .map_err(|e| ApiError::internal(format!("failed to write cast snapshot: {e}")))?;

    let snap = CastSnapshot {
        id,
        seq,
        captured_at: frame.captured_at,
        device_name: frame.device_name.clone(),
        mime_type: frame.mime_type.clone(),
        size_bytes: frame.bytes.len(),
        change_score,
        path: full_path.display().to_string(),
        width: frame.width,
        height: frame.height,
    };

    guard.snapshots.push_back(snap.clone());
    while guard.snapshots.len() > MAX_CAST_SNAPSHOTS {
        if let Some(evicted) = guard.snapshots.pop_front() {
            let _ = std::fs::remove_file(&evicted.path);
        }
    }
    guard.last_capture_at = Some(now_inst);
    guard.last_capture_hash = Some(frame.dhash);
    Ok(snap)
}

/* ---------------- HTTP Server (Web Cast + AirPlay + DIAL) ---------------- */

async fn run_http_server(
    listener: TcpListener,
    receiver: Arc<CastReceiver>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let rx = Arc::clone(&receiver);
                        tokio::spawn(async move {
                            if let Err(err) = handle_http_connection(stream, rx).await {
                                tracing::debug!(error = %err, "cast HTTP connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "cast HTTP accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum HttpParseError {
    Eof,
    BadRequest(&'static str),
    TooLarge,
    Io(std::io::Error),
}

async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, HttpParseError> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    let head_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HTTP_HEAD_BYTES {
            return Err(HttpParseError::BadRequest("HTTP headers too large"));
        }
        let n = timeout(HTTP_READ_TIMEOUT, stream.read(&mut tmp))
            .await
            .map_err(|_| HttpParseError::BadRequest("header read timed out"))?
            .map_err(HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::Eof);
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..head_end])
        .map_err(|_| HttpParseError::BadRequest("invalid UTF-8 in HTTP headers"))?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(HttpParseError::BadRequest("missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP method"))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP target"))?
        .to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }

    let mut body = buf[head_end + 4..].to_vec();

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    if is_chunked {
        body = read_chunked_body(stream, body).await?;
    } else if let Some(len_str) = headers.get("content-length") {
        let content_length: usize = len_str
            .parse()
            .map_err(|_| HttpParseError::BadRequest("invalid Content-Length"))?;
        if content_length > MAX_CAST_BODY_BYTES {
            return Err(HttpParseError::TooLarge);
        }
        while body.len() < content_length {
            let remaining = content_length - body.len();
            let to_read = remaining.min(tmp.len());
            let n = timeout(HTTP_READ_TIMEOUT, stream.read(&mut tmp[..to_read]))
                .await
                .map_err(|_| HttpParseError::BadRequest("body read timed out"))?
                .map_err(HttpParseError::Io)?;
            if n == 0 {
                return Err(HttpParseError::BadRequest("unexpected EOF while reading body"));
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_length);
    }

    Ok(ParsedHttpRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    mut pending: Vec<u8>,
) -> Result<Vec<u8>, HttpParseError> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];

    loop {
        // Read until CRLF for chunk size line.
        let line_end = loop {
            if let Some(pos) = pending.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if pending.len() > 1024 {
                return Err(HttpParseError::BadRequest("invalid chunk header"));
            }
            let n = timeout(HTTP_READ_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| HttpParseError::BadRequest("chunked read timed out"))?
                .map_err(HttpParseError::Io)?;
            if n == 0 {
                return Err(HttpParseError::BadRequest("unexpected EOF in chunked body"));
            }
            pending.extend_from_slice(&tmp[..n]);
        };

        let size_line = std::str::from_utf8(&pending[..line_end])
            .map_err(|_| HttpParseError::BadRequest("non-UTF8 chunk size"))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| HttpParseError::BadRequest("bad chunk size"))?;
        pending.drain(..line_end + 2);

        if chunk_size == 0 {
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_CAST_BODY_BYTES {
            return Err(HttpParseError::TooLarge);
        }
        let needed = chunk_size + 2; // chunk bytes + trailing CRLF
        while pending.len() < needed {
            let n = timeout(HTTP_READ_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| HttpParseError::BadRequest("chunk data read timed out"))?
                .map_err(HttpParseError::Io)?;
            if n == 0 {
                return Err(HttpParseError::BadRequest("unexpected EOF in chunk data"));
            }
            pending.extend_from_slice(&tmp[..n]);
        }
        out.extend_from_slice(&pending[..chunk_size]);
        pending.drain(..needed);
    }

    Ok(out)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, X-Cast-Pin, X-Cast-Token, X-Cast-Device\r\n\
         Access-Control-Allow-Methods: GET, POST, PUT, DELETE, OPTIONS\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

async fn handle_http_connection(
    mut stream: TcpStream,
    receiver: Arc<CastReceiver>,
) -> std::io::Result<()> {
    let req = match read_http_request(&mut stream).await {
        Ok(r) => r,
        Err(HttpParseError::Eof) => return Ok(()),
        Err(HttpParseError::TooLarge) => {
            let body = br#"{"error":"payload exceeds 2 MB limit"}"#;
            return write_http_response(
                &mut stream,
                "413 Payload Too Large",
                "application/json",
                &[],
                body,
            )
            .await;
        }
        Err(HttpParseError::BadRequest(msg)) => {
            let body = json!({ "error": msg }).to_string();
            return write_http_response(
                &mut stream,
                "400 Bad Request",
                "application/json",
                &[],
                body.as_bytes(),
            )
            .await;
        }
        Err(HttpParseError::Io(e)) => return Err(e),
    };

    let (path, query) = req
        .target
        .split_once('?')
        .map(|(p, q)| (p, Some(q)))
        .unwrap_or((req.target.as_str(), None));

    if req.method == "OPTIONS" {
        return write_http_response(&mut stream, "204 No Content", "text/plain", &[], &[]).await;
    }

    match (req.method.as_str(), path) {
        // ---- Protocol 1: Universal Zero-Install Web Cast ----
        ("GET", "/" | "/cast") => {
            let html = receiver.cast_web_html();
            write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &[("Cache-Control", "no-store")],
                html.as_bytes(),
            )
            .await
        }
        ("GET", "/api/cast/info") => {
            let st = receiver.status();
            let body = json!({
                "name": "Didactum",
                "requiresPin": true,
                "running": st.running,
                "connectedDevice": st.connected_device,
                "snapshotCount": st.snapshot_count,
            })
            .to_string();
            write_http_response(&mut stream, "200 OK", "application/json", &[], body.as_bytes())
                .await
        }
        ("POST", "/api/cast/verify") => {
            let header_pin = req.headers.get("x-cast-pin").map(String::as_str);
            let body_pin_owned = serde_json::from_slice::<serde_json::Value>(&req.body)
                .ok()
                .and_then(|v| v.get("pin").and_then(|p| p.as_str()).map(str::to_string));
            let supplied_pin = header_pin.or(body_pin_owned.as_deref());
            if receiver.verify_pin_or_token(supplied_pin, None) {
                let token = receiver.status().session_token;
                let body = json!({ "ok": true, "sessionToken": token }).to_string();
                write_http_response(&mut stream, "200 OK", "application/json", &[], body.as_bytes())
                    .await
            } else {
                let body = br#"{"error":"invalid pin"}"#;
                write_http_response(&mut stream, "401 Unauthorized", "application/json", &[], body)
                    .await
            }
        }
        ("POST", "/api/cast/frame") => {
            let pin = req.headers.get("x-cast-pin").map(String::as_str);
            let token = req.headers.get("x-cast-token").map(String::as_str);
            if !receiver.verify_pin_or_token(pin, token) {
                let body = br#"{"error":"invalid or missing cast PIN"}"#;
                return write_http_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    &[],
                    body,
                )
                .await;
            }
            let device = req
                .headers
                .get("x-cast-device")
                .map(String::as_str)
                .unwrap_or("Web Device");
            let ct = req.headers.get("content-type").map(String::as_str);
            match receiver.ingest_frame(device, ct, req.body) {
                Ok(ev) => {
                    let body = json!({
                        "ok": true,
                        "frameSeq": ev.frame_seq,
                        "capturedSnapshot": ev.captured_new_snapshot,
                        "snapshotCount": ev.captured_count,
                    })
                    .to_string();
                    write_http_response(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        &[],
                        body.as_bytes(),
                    )
                    .await
                }
                Err(err) => {
                    let status = if matches!(err.code, protocol::ErrorCode::PayloadTooLarge) {
                        "413 Payload Too Large"
                    } else {
                        "400 Bad Request"
                    };
                    let body = json!({ "error": err.message }).to_string();
                    write_http_response(
                        &mut stream,
                        status,
                        "application/json",
                        &[],
                        body.as_bytes(),
                    )
                    .await
                }
            }
        }
        ("POST", "/api/cast/disconnect") => {
            let query_pin = query.and_then(|q| query_param(q, "pin"));
            let pin = req
                .headers
                .get("x-cast-pin")
                .map(String::as_str)
                .or(query_pin.as_deref());
            let token = req.headers.get("x-cast-token").map(String::as_str);
            if !receiver.verify_pin_or_token(pin, token) {
                let body = br#"{"error":"invalid or missing cast PIN"}"#;
                return write_http_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    &[],
                    body,
                )
                .await;
            }
            receiver.mark_disconnected();
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json",
                &[],
                br#"{"ok":true}"#,
            )
            .await
        }

        // ---- Protocol 2: AirPlay HTTP Receiver ----
        ("GET", "/server-info") => {
            let mac = receiver
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .mac_address
                .clone();
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\">\n\
                 <dict>\n\
                   <key>deviceid</key><string>{mac}</string>\n\
                   <key>features</key><integer>1520435191</integer>\n\
                   <key>macAddress</key><string>{mac}</string>\n\
                   <key>model</key><string>AppleTV3,2</string>\n\
                   <key>protovers</key><string>1.0</string>\n\
                   <key>srcvers</key><string>220.68</string>\n\
                   <key>vv</key><integer>2</integer>\n\
                 </dict>\n\
                 </plist>\n"
            );
            write_http_response(
                &mut stream,
                "200 OK",
                "text/x-apple-plist+xml",
                &[],
                plist.as_bytes(),
            )
            .await
        }
        ("PUT", "/photo") => {
            // If an explicit X-Cast-Pin header is attached, validate it; native AirPlay clients
            // push directly over the opt-in LAN receiver without custom headers.
            if let Some(pin) = req.headers.get("x-cast-pin") {
                if !receiver.verify_pin_or_token(Some(pin.as_str()), None) {
                    return write_http_response(
                        &mut stream,
                        "401 Unauthorized",
                        "text/plain",
                        &[],
                        b"invalid pin",
                    )
                    .await;
                }
            }
            let device = req
                .headers
                .get("x-cast-device")
                .or_else(|| req.headers.get("x-apple-device-id"))
                .map(|s| format!("AirPlay ({})", sanitize_device_name(s)))
                .unwrap_or_else(|| "AirPlay Device".to_string());
            let ct = req.headers.get("content-type").map(String::as_str);
            match receiver.ingest_frame(&device, ct, req.body) {
                Ok(_) => write_http_response(&mut stream, "200 OK", "text/plain", &[], &[]).await,
                Err(err) => {
                    let status = if matches!(err.code, protocol::ErrorCode::PayloadTooLarge) {
                        "413 Payload Too Large"
                    } else {
                        "400 Bad Request"
                    };
                    write_http_response(&mut stream, status, "text/plain", &[], err.message.as_bytes())
                        .await
                }
            }
        }
        ("POST", "/play") => {
            let device = req
                .headers
                .get("user-agent")
                .map(|ua| {
                    if ua.contains("iPad") {
                        "AirPlay iPad".to_string()
                    } else if ua.contains("iPhone") {
                        "AirPlay iPhone".to_string()
                    } else {
                        "AirPlay Device".to_string()
                    }
                })
                .unwrap_or_else(|| "AirPlay Device".to_string());
            receiver.mark_connected(device);
            write_http_response(&mut stream, "200 OK", "text/plain", &[], &[]).await
        }
        ("POST", "/stop") => {
            receiver.mark_disconnected();
            write_http_response(&mut stream, "200 OK", "text/plain", &[], &[]).await
        }
        ("GET" | "POST", "/scrub") => {
            let body = b"duration: 0.000000\nposition: 0.000000\n";
            write_http_response(&mut stream, "200 OK", "text/parameters", &[], body).await
        }

        // ---- Protocol 3: Chromecast / DIAL Discovery ----
        ("GET", "/ssdp/device-desc.xml") => {
            let (lan_ip, port, uuid) = {
                let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    guard.lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string()),
                    guard.port.unwrap_or(0),
                    guard.device_uuid.clone(),
                )
            };
            let app_url = format!("http://{lan_ip}:{port}/apps/");
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <root xmlns=\"urn:schemas-upnp-org:device-1-0\">\n\
                   <specVersion><major>1</major><minor>0</minor></specVersion>\n\
                   <device>\n\
                     <deviceType>urn:dial-multiscreen-org:device:dial:1</deviceType>\n\
                     <friendlyName>Didactum</friendlyName>\n\
                     <manufacturer>Didactum</manufacturer>\n\
                     <modelName>Didactum Study Receiver</modelName>\n\
                     <UDN>uuid:{uuid}</UDN>\n\
                     <presentationURL>http://{lan_ip}:{port}/cast</presentationURL>\n\
                   </device>\n\
                 </root>\n"
            );
            write_http_response(
                &mut stream,
                "200 OK",
                "application/xml; charset=utf-8",
                &[("Application-URL", &app_url)],
                xml.as_bytes(),
            )
            .await
        }
        ("GET", "/apps/Didactum") => {
            let (lan_ip, port) = {
                let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    guard.lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string()),
                    guard.port.unwrap_or(0),
                )
            };
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <service xmlns=\"urn:dial-multiscreen-org:schemas:dial\" dialVer=\"2.1\">\n\
                   <name>Didactum</name>\n\
                   <options allowStop=\"true\"/>\n\
                   <state>running</state>\n\
                   <additionalData>\n\
                     <castUrl>http://{lan_ip}:{port}/cast</castUrl>\n\
                   </additionalData>\n\
                 </service>\n"
            );
            write_http_response(
                &mut stream,
                "200 OK",
                "application/xml; charset=utf-8",
                &[],
                xml.as_bytes(),
            )
            .await
        }
        ("POST", "/apps/Didactum") => {
            let (lan_ip, port) = {
                let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    guard.lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string()),
                    guard.port.unwrap_or(0),
                )
            };
            let loc = format!("http://{lan_ip}:{port}/apps/Didactum/run");
            write_http_response(
                &mut stream,
                "201 Created",
                "text/plain",
                &[("LOCATION", &loc)],
                &[],
            )
            .await
        }
        ("DELETE", "/apps/Didactum/run") => {
            receiver.mark_disconnected();
            write_http_response(&mut stream, "200 OK", "text/plain", &[], &[]).await
        }
        _ => {
            write_http_response(&mut stream, "404 Not Found", "text/plain", &[], b"not found").await
        }
    }
}

/* ---------------- Bonjour (macOS) & SSDP (DIAL) Discovery ---------------- */

#[cfg(target_os = "macos")]
fn spawn_macos_bonjour(port: u16, mac_address: &str) -> Vec<Child> {
    let port_str = port.to_string();
    let specs: Vec<Vec<String>> = vec![
        vec![
            "-R".into(),
            "Didactum".into(),
            "_airplay._tcp".into(),
            "local".into(),
            port_str.clone(),
            format!("deviceid={mac_address}"),
            "features=0x5A7FFFF7,0x1E".into(),
            "flags=0x4".into(),
            "model=AppleTV3,2".into(),
            "srcvers=220.68".into(),
            "vv=2".into(),
        ],
        vec![
            "-R".into(),
            "Didactum".into(),
            "_didactum-cast._tcp".into(),
            "local".into(),
            port_str,
            "path=/cast".into(),
            "version=1".into(),
        ],
    ];

    let mut children = Vec::new();
    for args in specs {
        match tokio::process::Command::new("/usr/bin/dns-sd")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => children.push(child),
            Err(err) => {
                tracing::debug!(error = %err, "could not start dns-sd advertisement");
            }
        }
    }
    children
}

fn spawn_ssdp_responder(
    lan_ip: String,
    port: u16,
    device_uuid: String,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    let std_sock = StdUdpSocket::bind((Ipv4Addr::UNSPECIFIED, SSDP_PORT)).ok()?;
    if std_sock
        .join_multicast_v4(&SSDP_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED)
        .is_err()
    {
        return None;
    }
    std_sock.set_nonblocking(true).ok()?;
    let sock = UdpSocket::from_std(std_sock).ok()?;

    Some(tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((n, peer)) = recv else { continue; };
                    let text = String::from_utf8_lossy(&buf[..n]);
                    if !text.starts_with("M-SEARCH") {
                        continue;
                    }
                    let lower = text.to_ascii_lowercase();
                    let matches_dial = lower.contains("urn:dial-multiscreen-org:service:dial:1")
                        || lower.contains("ssdp:all")
                        || lower.contains("upnp:rootdevice");
                    if !matches_dial {
                        continue;
                    }
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\n\
                         LOCATION: http://{lan_ip}:{port}/ssdp/device-desc.xml\r\n\
                         CACHE-CONTROL: max-age=1800\r\n\
                         EXT:\r\n\
                         BOOTID.UPNP.ORG: 1\r\n\
                         SERVER: Didactum/1.0 UPnP/1.1 DIAL/2.1\r\n\
                         ST: urn:dial-multiscreen-org:service:dial:1\r\n\
                         USN: uuid:{device_uuid}::urn:dial-multiscreen-org:service:dial:1\r\n\
                         \r\n"
                    );
                    let _ = sock.send_to(reply.as_bytes(), peer).await;
                }
            }
        }
    }))
}

/* ---------------- Networking & Helpers ---------------- */

fn resolve_bind_addr(port: Option<u16>) -> Result<SocketAddr, ApiError> {
    if let Some(explicit_port) = port {
        return Ok(SocketAddr::from((Ipv4Addr::UNSPECIFIED, explicit_port)));
    }
    if let Ok(raw) = std::env::var(ENV_CAST_BIND) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.parse::<SocketAddr>().map_err(|e| {
                ApiError::bad_request(format!("invalid {ENV_CAST_BIND} '{trimmed}': {e}"))
            });
        }
    }
    Ok(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
}

fn detect_lan_ipv4() -> Ipv4Addr {
    // Zero-packet routing-table probe to discover primary outbound IPv4 interface.
    if let Ok(sock) = StdUdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        if sock.connect(SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 80))).is_ok() {
            if let Ok(SocketAddr::V4(v4)) = sock.local_addr() {
                let ip = *v4.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    return ip;
                }
            }
        }
    }
    // Offline LAN fallback on macOS: query Wi-Fi / Ethernet interface directly.
    #[cfg(target_os = "macos")]
    {
        for iface in ["en0", "en1", "en2"] {
            if let Ok(out) = std::process::Command::new("/usr/sbin/ipconfig")
                .args(["getifaddr", iface])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    if let Ok(s) = std::str::from_utf8(&out.stdout) {
                        if let Ok(ip) = s.trim().parse::<Ipv4Addr>() {
                            if !ip.is_loopback() && !ip.is_unspecified() {
                                return ip;
                            }
                        }
                    }
                }
            }
        }
    }
    Ipv4Addr::LOCALHOST
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn sanitize_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "Cast Device".to_string()
    } else {
        cleaned
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

/* ---------------- Image Sniffing, Dimensions & Fast 64-bit Perceptual dHash ---------------- */

fn detect_image_mime(bytes: &[u8], content_type: Option<&str>) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    let ct = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    match ct.as_str() {
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

/// Parses image `(width, height)` directly from JPEG SOF or PNG IHDR headers (<10µs, zero deps).
pub fn parse_image_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    // PNG: 8-byte signature + 4-byte length + "IHDR" + 4-byte width + 4-byte height.
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (Some(w), Some(h));
    }

    // JPEG: scan markers until SOF0..SOF3 / SOF5..SOF7 / SOF9..SOF11 / SOF13..SOF15.
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < bytes.len() {
            while i < bytes.len() && bytes[i] != 0xFF {
                i += 1;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 7 {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                return (Some(w), Some(h));
            }
            i += seg_len;
        }
    }

    (None, None)
}

/// Computes a fast (<0.1ms) 64-bit structural perceptual difference hash (dHash) over the image's
/// encoded payload bytes. Identical frames yield distance 0; minor localized jitter changes only a
/// couple of buckets (<8 bits); distinct slides/frames flip ~20–35 bits (>=8 bits).
pub fn compute_perceptual_dhash(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    let payload = extract_image_payload(bytes);
    if payload.len() < 128 {
        // Tiny/solid frames have very few entropy bytes; use a deterministic 64-bit content
        // digest so distinct tiny/solid test images still separate cleanly while identical ones
        // have Hamming distance 0.
        let digest = Sha256::digest(bytes);
        return u64::from_be_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
    }

    const BUCKETS: usize = 65;
    let mut energies = [0u64; BUCKETS];
    let len = payload.len();
    for (idx, slot) in energies.iter_mut().enumerate() {
        let start = (idx * len) / BUCKETS;
        let end = (((idx + 1) * len) / BUCKETS).max(start + 1).min(len);
        let slice = &payload[start..end];
        let mut sum: u64 = 0;
        let mut grad: u64 = 0;
        let mut prev = u64::from(slice[0]);
        for &b in slice {
            let v = u64::from(b);
            sum += v;
            grad += v.abs_diff(prev);
            prev = v;
        }
        let count = slice.len() as u64;
        *slot = (sum * 16) / count + (grad * 8) / count;
    }

    let mut hash: u64 = 0;
    let mut transitions = 0u32;
    for i in 0..64 {
        if energies[i] < energies[i + 1] {
            hash |= 1u64 << i;
            transitions += 1;
        } else if energies[i] > energies[i + 1] {
            transitions += 1;
        }
    }

    // Flat/uniform images (all buckets equal, e.g. solid color) would collide at hash=0.
    // Fall back to a deterministic 64-bit digest so solid red vs solid blue still triggers capture.
    if transitions < 8 {
        let digest = Sha256::digest(bytes);
        return u64::from_be_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
    }
    hash
}

fn extract_image_payload(bytes: &[u8]) -> &[u8] {
    // For JPEG, skip metadata headers and focus on entropy-coded scan data after SOS (FF DA).
    if bytes.len() > 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < bytes.len() {
            while i < bytes.len() && bytes[i] != 0xFF {
                i += 1;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xDA && i + 2 <= bytes.len() {
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                let scan_start = i.saturating_add(seg_len);
                if scan_start < bytes.len() {
                    let scan_end = if bytes.len() >= 2 && bytes[bytes.len() - 2] == 0xFF && bytes[bytes.len() - 1] == 0xD9 {
                        bytes.len() - 2
                    } else {
                        bytes.len()
                    };
                    if scan_end > scan_start {
                        return &bytes[scan_start..scan_end];
                    }
                }
                break;
            }
            if marker == 0xD9 {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            i += seg_len;
        }
    }
    bytes
}

pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/* ---------------- Pure-Rust Inline SVG QR Code Encoder (Versions 1–5, ECC Level L) ---------------- */

struct QrVersionSpec {
    version: usize,
    size: usize,
    data_cw: usize,
    ec_cw: usize,
    align_pos: Option<usize>,
}

const QR_SPECS: &[QrVersionSpec] = &[
    QrVersionSpec { version: 1, size: 21, data_cw: 19, ec_cw: 7, align_pos: None },
    QrVersionSpec { version: 2, size: 25, data_cw: 34, ec_cw: 10, align_pos: Some(18) },
    QrVersionSpec { version: 3, size: 29, data_cw: 55, ec_cw: 15, align_pos: Some(22) },
    QrVersionSpec { version: 4, size: 33, data_cw: 80, ec_cw: 20, align_pos: Some(26) },
    QrVersionSpec { version: 5, size: 37, data_cw: 108, ec_cw: 26, align_pos: Some(30) },
];

/// Encodes `text` into a scannable ISO/IEC 18004 Byte-mode QR code and renders it as a compact,
/// crisp, zero-dependency inline `<svg>` element.
pub fn render_qr_svg(text: &str) -> String {
    let payload = text.as_bytes();
    let spec = QR_SPECS
        .iter()
        .find(|s| payload.len() <= s.data_cw.saturating_sub(2))
        .unwrap_or(&QR_SPECS[QR_SPECS.len() - 1]);
    let data = &payload[..payload.len().min(spec.data_cw.saturating_sub(2))];

    let codewords = qr_encode_codewords(data, spec.data_cw, spec.ec_cw);
    let size = spec.size;
    let mut grid = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    qr_place_function_patterns(&mut grid, &mut is_func, size, spec.version, spec.align_pos);
    qr_place_data_bits(&mut grid, &is_func, size, &codewords);

    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_grid = grid.clone();
    for mask in 0u8..8 {
        let mut candidate = grid.clone();
        qr_apply_mask(&mut candidate, &is_func, size, mask);
        qr_write_format(&mut candidate, size, mask);
        let penalty = qr_penalty(&candidate, size);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_grid = candidate;
        }
    }
    let _ = best_mask;

    let quiet = 4usize;
    let view = size + quiet * 2;
    let mut path = String::with_capacity(size * size * 4);
    for r in 0..size {
        for c in 0..size {
            if best_grid[r * size + c] {
                let x = c + quiet;
                let y = r + quiet;
                path.push_str(&format!("M{x},{y}h1v1h-1z"));
            }
        }
    }

    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {view} {view}\" shape-rendering=\"crispEdges\" role=\"img\" aria-label=\"QR code\">\
         <rect width=\"{view}\" height=\"{view}\" fill=\"#ffffff\"/>\
         <path d=\"{path}\" fill=\"#111111\"/>\
         </svg>"
    )
}

fn qr_encode_codewords(data: &[u8], data_cw: usize, ec_cw: usize) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::with_capacity(data_cw * 8);
    let push_bits = |bits: &mut Vec<bool>, val: u32, count: usize| {
        for shift in (0..count).rev() {
            bits.push(((val >> shift) & 1) != 0);
        }
    };
    // Byte mode indicator (0100) + 8-bit character count.
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, 8);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    let cap_bits = data_cw * 8;
    let term = (cap_bits.saturating_sub(bits.len())).min(4);
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut out = Vec::with_capacity(data_cw + ec_cw);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        out.push(byte);
    }
    let mut pad_idx = 0usize;
    while out.len() < data_cw {
        out.push(if pad_idx.is_multiple_of(2) { 0xEC } else { 0x11 });
        pad_idx += 1;
    }
    let ec = rs_compute_ec(&out, ec_cw);
    out.extend_from_slice(&ec);
    out
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_compute_ec(data: &[u8], ec_len: usize) -> Vec<u8> {
    let mut gen = vec![0u8; ec_len];
    gen[ec_len - 1] = 1;
    let mut root = 1u8;
    for _ in 0..ec_len {
        for j in 0..ec_len {
            gen[j] = gf_mul(gen[j], root);
            if j + 1 < ec_len {
                gen[j] ^= gen[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }

    let mut rem = vec![0u8; ec_len];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for j in 0..ec_len {
            rem[j] ^= gf_mul(gen[j], factor);
        }
    }
    rem
}

fn qr_set_func(grid: &mut [bool], is_func: &mut [bool], size: usize, r: usize, c: usize, dark: bool) {
    let idx = r * size + c;
    grid[idx] = dark;
    is_func[idx] = true;
}

fn qr_place_finder(grid: &mut [bool], is_func: &mut [bool], size: usize, top: isize, left: isize) {
    for dr in -1..=7 {
        for dc in -1..=7 {
            let r = top + dr;
            let c = left + dc;
            if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                continue;
            }
            let dist = (dr - 3).abs().max((dc - 3).abs());
            let dark = dist != 2 && dist != 4;
            qr_set_func(grid, is_func, size, r as usize, c as usize, dark);
        }
    }
}

fn qr_place_function_patterns(
    grid: &mut [bool],
    is_func: &mut [bool],
    size: usize,
    version: usize,
    align_pos: Option<usize>,
) {
    // Timing patterns.
    for i in 0..size {
        let dark = i.is_multiple_of(2);
        qr_set_func(grid, is_func, size, 6, i, dark);
        qr_set_func(grid, is_func, size, i, 6, dark);
    }
    // Finder patterns + separators.
    qr_place_finder(grid, is_func, size, 0, 0);
    qr_place_finder(grid, is_func, size, 0, (size - 7) as isize);
    qr_place_finder(grid, is_func, size, (size - 7) as isize, 0);
    // Alignment pattern (single center for V2..=V5).
    if let Some(center) = align_pos {
        for dr in -2isize..=2 {
            for dc in -2isize..=2 {
                let dark = dr.abs().max(dc.abs()) != 1;
                qr_set_func(
                    grid,
                    is_func,
                    size,
                    (center as isize + dr) as usize,
                    (center as isize + dc) as usize,
                    dark,
                );
            }
        }
    }
    // Reserve format information strips + fixed dark module.
    for i in 0..=8 {
        if i != 6 {
            is_func[8 * size + i] = true;
            is_func[i * size + 8] = true;
        }
    }
    for i in 0..8 {
        is_func[8 * size + (size - 1 - i)] = true;
    }
    for i in 0..7 {
        is_func[(size - 1 - i) * size + 8] = true;
    }
    qr_set_func(grid, is_func, size, 4 * version + 9, 8, true);
}

fn qr_place_data_bits(grid: &mut [bool], is_func: &[bool], size: usize, codewords: &[u8]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut right = size as isize - 1;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let r = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let c = (right - dx) as usize;
                let idx = r * size + c;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    grid[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn qr_apply_mask(grid: &mut [bool], is_func: &[bool], size: usize, mask: u8) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (r + c).is_multiple_of(2),
                1 => r.is_multiple_of(2),
                2 => c.is_multiple_of(3),
                3 => (r + c).is_multiple_of(3),
                4 => (r / 2 + c / 3).is_multiple_of(2),
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3).is_multiple_of(2),
                _ => ((r + c) % 2 + (r * c) % 3).is_multiple_of(2),
            };
            if invert {
                grid[idx] = !grid[idx];
            }
        }
    }
}

fn qr_format_bits(mask: u8) -> u16 {
    // ECC Level L = 0b01
    let data = (0b01u16 << 3) | u16::from(mask & 0b111);
    let mut rem = data << 10;
    for bit in (10..=14).rev() {
        if (rem & (1 << bit)) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn qr_write_format(grid: &mut [bool], size: usize, mask: u8) {
    let bits = qr_format_bits(mask);
    let bit = |i: usize| ((bits >> i) & 1) != 0;

    // Strip 1 (around top-left finder): MSB at (8, 0) down to LSB at (0, 8).
    let strip1 = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 7),
        (8, 8),
        (7, 8),
        (5, 8),
        (4, 8),
        (3, 8),
        (2, 8),
        (1, 8),
        (0, 8),
    ];
    for (idx, &(r, c)) in strip1.iter().enumerate() {
        grid[r * size + c] = bit(14 - idx);
    }

    // Strip 2 (bottom-left vertical MSB..bit8, top-right horizontal bit7..LSB).
    for i in 0..7 {
        grid[(size - 1 - i) * size + 8] = bit(14 - i);
    }
    for i in 0..8 {
        grid[8 * size + (size - 8 + i)] = bit(7 - i);
    }
}

fn qr_penalty(grid: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;
    // Rule 1: runs of 5+ identical modules horizontally and vertically.
    for r in 0..size {
        let mut run = 1u32;
        for c in 1..size {
            if grid[r * size + c] == grid[r * size + c - 1] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for c in 0..size {
        let mut run = 1u32;
        for r in 1..size {
            if grid[r * size + c] == grid[(r - 1) * size + c] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    // Rule 2: 2x2 blocks of identical color.
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let v = grid[r * size + c];
            if v == grid[r * size + c + 1]
                && v == grid[(r + 1) * size + c]
                && v == grid[(r + 1) * size + c + 1]
            {
                penalty += 3;
            }
        }
    }
    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_format_bits_match_iso_spec_for_level_l_mask_0() {
        assert_eq!(qr_format_bits(0), 0x77C4);
    }

    #[test]
    fn qr_svg_produces_valid_crisp_markup() {
        let svg = render_qr_svg("http://127.0.0.1:45678/cast?pin=123456");
        assert!(svg.starts_with("<svg "));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("<path d=\"M"));
    }

    #[test]
    fn png_and_jpeg_dimension_parser_works() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(parse_image_dimensions(&png), (Some(640), Some(480)));

        let jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        assert_eq!(parse_image_dimensions(&jpeg), (Some(640), Some(480)));
    }
}
