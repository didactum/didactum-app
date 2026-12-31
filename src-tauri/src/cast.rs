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

use protocol::clock::{now_millis, now_secs};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use http::header::{HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use protocol::ApiError;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::process::Child;
use tokio::sync::{broadcast, mpsc, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{timeout, timeout_at};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::TlsAcceptor;

use crate::cast_study::{
    self, CastStudyStatus, StudyPosition, StudyPulseInput, StudyPulseState, StudyShare,
};
use crate::kiosk::constant_time_eq;
use crate::state::AppEvent;

pub const EVENT_CAST_STATUS: &str = protocol::brand_msg!("cast-status");
pub const EVENT_CAST_FRAME: &str = protocol::brand_msg!("cast-frame");
pub const EVENT_DECK_COMMAND: &str = protocol::brand_msg!("deck-command");

pub const ENV_CAST_BIND: &str = protocol::brand_env!("CAST_BIND");
pub const ENV_CAST_NO_DISCOVERY: &str = protocol::brand_env!("CAST_NO_DISCOVERY");
pub const ENV_CAST_SETTLE_MS: &str = protocol::brand_env!("CAST_SETTLE_MS");
pub const ENV_AIRPLAY_BRIDGE_BIN: &str = protocol::brand_env!("AIRPLAY_BRIDGE_BIN");

pub const MAX_CAST_BODY_BYTES: usize = 4 * 1024 * 1024;
const CAST_FRAME_MAX_DIM: u32 = 2048;
pub const MAX_CAST_SNAPSHOTS: usize = 24;
const MAX_CONNECTIONS: usize = 128;
/// Default cap of maximally distinct keyframes selected for Cast-to-Interactive-Deck.
pub const DEFAULT_DECK_MAX_SNAPSHOTS: usize = 12;
pub const DEFAULT_CAPTURE_INTERVAL_SECS: u64 = 15;
pub const MIN_CAPTURE_INTERVAL_SECS: u64 = 5;
pub const MAX_CAPTURE_INTERVAL_SECS: u64 = 120;
pub const DEFAULT_MIN_CHANGE_COOLDOWN_SECS: u64 = 2;
pub const CHANGE_THRESHOLD_BITS: u32 = 7;
pub const TILE_CHANGE_THRESHOLD: u8 = 18;
pub const DEFAULT_SETTLE_DELAY_MS: u64 = 1_800;
pub const DEFAULT_MAX_SETTLE_WAIT_MS: u64 = 4_000;
pub const MAJOR_SCENE_JUMP_BITS: u32 = 20;
/// Poll interval for detecting primary LAN IP changes (Wi-Fi switch / wake from sleep).
pub const LAN_IP_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Honest AirPlay capability bitmask: Photo (0x02) + Slideshow (0x20) = 0x22.
/// Screen Mirroring (0x80) is intentionally omitted so iPad Control Center never hits a 404.
pub const AIRPLAY_HONEST_FEATURES_MASK: u64 = 0x22;
/// Screen Mirroring capability bit in AirPlay features bitmask (must remain 0).
pub const AIRPLAY_SCREEN_MIRRORING_BIT: u64 = 0x80;
/// Longest advertised name: 48 characters that still fit one 63-byte Bonjour (DNS) label.
const MAX_DISPLAY_NAME_CHARS: usize = 48;
const MAX_DISPLAY_NAME_BYTES: usize = 63;
/// Fixed default LAN Cast port so Chromebook bookmarks stay stable across restarts.
pub const DEFAULT_CAST_PORT: u16 = 7788;
/// Maximum persisted paired devices stored in `cast_trusted_devices.json`.
pub const MAX_TRUSTED_DEVICES: usize = 32;
const TRUSTED_DEVICES_FILENAME: &str = "cast_trusted_devices.json";

const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PEEK_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_SSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(50);
const DNSSD_SIGTERM_GRACE: Duration = Duration::from_millis(150);
const AIRPLAY_BRIDGE_SIGTERM_GRACE: Duration = Duration::from_millis(500);
const AIRPLAY_LIVENESS_POLL_INTERVAL: Duration = Duration::from_millis(400);
const SIDECAR_RESPAWN_SETTLE_DELAY: Duration = Duration::from_millis(100);
const MAX_SIDECAR_RESTART_ATTEMPTS: u32 = 3;
const MAX_DNSSD_RESTART_ATTEMPTS: u32 = 3;
const LIVENESS_STABLE_RESET_AFTER: Duration = Duration::from_secs(30);
#[cfg(windows)]
const AIRPLAY_BRIDGE_BINARY_NAME: &str = "didactum-airplay-bridge.exe";
#[cfg(not(windows))]
const AIRPLAY_BRIDGE_BINARY_NAME: &str = "didactum-airplay-bridge";
const TLS_CERT_VALIDITY_DAYS: &str = "397";
const TLS_CERT_RENEW_AFTER: Duration = Duration::from_secs(300 * 24 * 60 * 60);
const MJPEG_BOUNDARY: &str = "didactumframe";
const SSDP_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;

const CAST_WEB_HTML: &str = include_str!("cast_web.html");

/// Teacher Sight's note as the casting device shows it (`coach_cue` on `/api/cast/events`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoachCue {
    pub seq: u64,
    pub verdict: crate::cast_sight::SightVerdict,
    pub headline: String,
    pub feedback: String,
}

/// Compact live state broadcast by an open `<didactum-deck>` for the phone wireless clicker
/// and speaker-notes teleprompter over `/api/cast/events` SSE.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeckState {
    pub slide_index: usize,
    pub slide_count: usize,
    pub build_step: usize,
    pub build_count: usize,
    pub title: String,
    pub notes: String,
}

/// Remote presenter command dispatched from a paired phone (`POST /api/cast/remote`) to the
/// currently open `<didactum-deck>` via `AppEvent::DeckCommand` -> `MessagePort`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeckCommandEvent {
    pub action: String,
}

/// Explicit trust policy gating AirPlay Photo/Slideshow HTTP endpoints.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AirPlayTrustPolicy {
    /// Allow AirPlay Photo/Slideshow from local-network / loopback peers (still checks PIN if provided).
    #[default]
    LanPeers,
    /// Require a valid Cast PIN or persisted device trust token on AirPlay endpoints.
    PairedOnly,
    /// Disable AirPlay ingestion (Web Cast only).
    Disabled,
}

/// Persisted paired device record saved in `<data_dir>/cast_trusted_devices.json`.
/// Only the SHA-256 hash of the 256-bit trust token is stored on disk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrustedCastDevice {
    pub id: String,
    pub device_name: String,
    pub token_hash: String,
    pub paired_at: i64,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastStatus {
    pub running: bool,
    pub display_name: String,
    pub port: Option<u16>,
    pub lan_ip: Option<String>,
    pub url: Option<String>,
    pub https_url: Option<String>,
    pub loopback_base_url: Option<String>,
    pub stream_token: Option<String>,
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
    pub trusted_device_count: usize,
    pub airplay_policy: AirPlayTrustPolicy,
    /// The lesson classmates can follow at `/study`, when one is shared.
    #[serde(default)]
    pub study: Option<CastStudyStatus>,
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
    #[serde(default)]
    pub tile_max_delta: u8,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// 64-bit spatial perceptual difference hash computed at ingest time.
    #[serde(default)]
    pub dhash: u64,
    /// Optional Tier-0 OCR excerpt cached for diversity selection and deck synthesis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CastTranscriptEvent {
    pub device_name: String,
    pub source: String,
    pub text: String,
    pub is_final: bool,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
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

/// Visual fingerprint of a decoded frame: spatial 9×8 horizontal-gradient dHash plus the
/// 16×16 8-bit grayscale luma grid used for 4×4 tile SAD localized-change detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSignature {
    pub dhash: u64,
    pub luma: Option<[u8; 256]>,
}

#[derive(Debug, Clone)]
struct LiveFrame {
    bytes: Arc<Vec<u8>>,
    mime_type: String,
    device_name: String,
    width: Option<u32>,
    height: Option<u32>,
    frame_seq: u64,
    captured_at: i64,
    signature: FrameSignature,
}

#[derive(Debug)]
struct DnssdChild {
    is_airplay: bool,
    child: Child,
}

#[derive(Debug)]
struct DiscoveryRuntime {
    ssdp_shutdown_tx: Option<watch::Sender<bool>>,
    ssdp_task: Option<JoinHandle<()>>,
    dnssd_children: Vec<DnssdChild>,
    dnssd_bin_override: Option<PathBuf>,
    advertising_airplay: bool,
    no_discovery: bool,
    bound_port: u16,
    device_uuid: String,
    mac_address: String,
}

impl DiscoveryRuntime {
    async fn stop_all(&mut self) {
        if let Some(tx) = self.ssdp_shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(ssdp) = self.ssdp_task.take() {
            ssdp.abort();
            let _ = ssdp.await;
        }
        let children: Vec<Child> = self.dnssd_children.drain(..).map(|d| d.child).collect();
        terminate_children_gracefully(children, DNSSD_SIGTERM_GRACE).await;
    }

    async fn start_or_restart(
        &mut self,
        lan_ip: &str,
        airplay_policy: AirPlayTrustPolicy,
        display_name: &str,
        advertise_airplay: bool,
    ) -> (bool, bool) {
        self.stop_all().await;
        self.advertising_airplay = advertise_airplay;
        if self.no_discovery {
            return (airplay_policy != AirPlayTrustPolicy::Disabled, true);
        }
        #[cfg(target_os = "macos")]
        let airplay_ready = {
            self.dnssd_children = spawn_macos_bonjour(
                self.dnssd_bin_override.as_deref(),
                display_name,
                self.bound_port,
                &self.mac_address,
                airplay_policy,
                advertise_airplay,
                Some(lan_ip),
            );
            let airplay_dnssd_live = self.dnssd_children.iter().any(|d| d.is_airplay);
            airplay_policy != AirPlayTrustPolicy::Disabled
                && (!advertise_airplay || airplay_dnssd_live)
        };
        #[cfg(not(target_os = "macos"))]
        let airplay_ready = {
            let _ = (&self.mac_address, &self.dnssd_bin_override, display_name, advertise_airplay);
            airplay_policy != AirPlayTrustPolicy::Disabled
        };
        let (ssdp_tx, ssdp_rx) = watch::channel(false);
        let ssdp = spawn_ssdp_responder(
            lan_ip.to_string(),
            self.bound_port,
            self.device_uuid.clone(),
            ssdp_rx,
        );
        let dial_ready = ssdp.is_some();
        self.ssdp_shutdown_tx = Some(ssdp_tx);
        self.ssdp_task = ssdp;
        (airplay_ready, dial_ready)
    }

    fn expected_dnssd_count(&self, airplay_policy: AirPlayTrustPolicy) -> usize {
        if self.no_discovery {
            return 0;
        }
        #[cfg(target_os = "macos")]
        {
            if self.advertising_airplay && airplay_policy != AirPlayTrustPolicy::Disabled {
                2
            } else {
                1
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = airplay_policy;
            0
        }
    }

    /// Reaps any exited `dns-sd` children and returns `(any_exited, airplay_exited)`.
    fn reap_dead_dnssd_children(&mut self) -> (bool, bool) {
        let mut any_exited = false;
        let mut airplay_exited = false;
        let mut kept = Vec::with_capacity(self.dnssd_children.len());
        for mut entry in self.dnssd_children.drain(..) {
            match entry.child.try_wait() {
                Ok(None) => kept.push(entry),
                Ok(Some(_)) | Err(_) => {
                    any_exited = true;
                    if entry.is_airplay {
                        airplay_exited = true;
                    }
                }
            }
        }
        self.dnssd_children = kept;
        (any_exited, airplay_exited)
    }

    fn has_live_airplay_dnssd(&mut self) -> bool {
        let _ = self.reap_dead_dnssd_children();
        self.dnssd_children.iter().any(|d| d.is_airplay)
    }
}

/// Sends `SIGTERM` to every child process (by exact PID) and waits up to `grace` for them to exit
/// cleanly (letting macOS `mDNSResponder` emit `TTL=0` goodbye packets) before falling back to
/// `SIGKILL`.
async fn terminate_children_gracefully(mut children: Vec<Child>, grace: Duration) {
    if children.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        for child in &children {
            if let Some(pid) = child.id() {
                let _ = tokio::process::Command::new("/bin/kill")
                    .args(["-TERM", &pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
        let deadline = tokio::time::Instant::now() + grace;
        for child in &mut children {
            if timeout_at(deadline, child.wait()).await.is_err() {
                let _ = child.kill().await;
                let _ = timeout(Duration::from_millis(500), child.wait()).await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
        for mut child in children {
            let _ = child.start_kill();
            let _ = timeout(Duration::from_secs(1), child.wait()).await;
        }
    }
}

/// Tracks every spawned per-connection HTTP/TLS/loopback task and every SSE/MJPEG streaming pump
/// so `CastReceiver::stop()` can abort and reap 100% of them with zero surviving tasks.
#[derive(Default)]
struct ConnectionTaskRegistry {
    tasks: Mutex<JoinSet<()>>,
}

impl std::fmt::Debug for ConnectionTaskRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("ConnectionTaskRegistry")
            .field("active_tasks", &len)
            .finish()
    }
}

impl ConnectionTaskRegistry {
    fn new() -> Self {
        Self {
            tasks: Mutex::new(JoinSet::new()),
        }
    }

    fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut set = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        while set.try_join_next().is_some() {}
        set.spawn(fut);
    }

    async fn abort_all_and_drain(&self) {
        loop {
            let mut set = {
                let mut guard = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.is_empty() {
                    break;
                }
                std::mem::take(&mut *guard)
            };
            set.abort_all();
            while set.join_next().await.is_some() {}
        }
    }
}

struct SseClientGuard(Arc<AtomicUsize>);

impl SseClientGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for SseClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Default)]
struct AirPlayWatchdogState {
    sidecar_expected: bool,
    sidecar_fallen_back: bool,
    sidecar_restarts: u32,
    sidecar_started_at: Option<Instant>,
    dnssd_exhausted: bool,
    dnssd_restarts: u32,
    dnssd_started_at: Option<Instant>,
}

struct StudyFollowerGuard {
    followers: Arc<AtomicUsize>,
    receiver: std::sync::Weak<CastReceiver>,
}

impl StudyFollowerGuard {
    fn new(receiver: &Arc<CastReceiver>) -> Self {
        receiver.study_followers.fetch_add(1, Ordering::SeqCst);
        receiver.emit_study_status_if_active();
        Self {
            followers: Arc::clone(&receiver.study_followers),
            receiver: Arc::downgrade(receiver),
        }
    }
}

impl Drop for StudyFollowerGuard {
    fn drop(&mut self) {
        self.followers.fetch_sub(1, Ordering::SeqCst);
        if let Some(receiver) = self.receiver.upgrade() {
            receiver.emit_study_status_if_active();
        }
    }
}

#[derive(Debug)]
struct RunningRuntime {
    sse_stop_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    http_task: JoinHandle<()>,
    loopback_task: JoinHandle<()>,
    lan_ip_monitor_task: Option<JoinHandle<()>>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    active_sse_clients: Arc<AtomicUsize>,
    discovery: Arc<tokio::sync::Mutex<DiscoveryRuntime>>,
    airplay_bridge: Option<crate::airplay_bridge::AirPlayBridgeServer>,
    airplay_sidecar: Arc<tokio::sync::Mutex<Option<Child>>>,
    airplay_watchdog: Arc<tokio::sync::Mutex<AirPlayWatchdogState>>,
    airplay_socket_path: Option<PathBuf>,
    no_discovery: bool,
}

struct CastInner {
    running: bool,
    display_name: String,
    port: Option<u16>,
    lan_ip: Option<String>,
    url: Option<String>,
    https_url: Option<String>,
    loopback_base_url: Option<String>,
    stream_token: Option<String>,
    pin: Option<String>,
    session_token: Option<String>,
    qr_svg: Option<String>,
    device_uuid: String,
    mac_address: String,
    connected_device: Option<String>,
    last_frame: Option<Arc<LiveFrame>>,
    frame_seq: u64,
    snapshot_seq: u64,
    sight_enabled: bool,
    capture_interval: Duration,
    min_change_cooldown: Duration,
    last_capture_at: Option<Instant>,
    last_capture_sig: Option<FrameSignature>,
    last_frame_snapshot: Option<(u64, CastSnapshot)>,
    settle_delay: Duration,
    max_settle_wait: Duration,
    last_settled_sig: Option<FrameSignature>,
    pending_settle_seq: Option<u64>,
    pending_candidate_sig: Option<FrameSignature>,
    first_pending_change_at: Option<Instant>,
    last_change_at: Option<Instant>,
    settle_generation: u64,
    settle_timer: Option<JoinHandle<()>>,
    snapshots_dir: PathBuf,
    snapshots_generation: u64,
    tls_dir: PathBuf,
    trusted_devices_path: PathBuf,
    trusted_devices: Vec<TrustedCastDevice>,
    tls_cert_der: Option<Vec<u8>>,
    snapshots: VecDeque<CastSnapshot>,
    airplay_ready: bool,
    dial_ready: bool,
    airplay_policy: AirPlayTrustPolicy,
    airplay_bridge_bin_override: Option<PathBuf>,
    dnssd_bin_override: Option<PathBuf>,
    study: Option<Arc<StudyShare>>,
    study_revision: u64,
    study_followers: Arc<AtomicUsize>,
    study_pulse: StudyPulseState,
}

impl CastInner {
    fn study_status(&self) -> Option<CastStudyStatus> {
        let share = self.study.as_ref()?;
        let base = self.url.as_deref()?.split_once("/cast")?.0;
        let url = format!("{base}/study?key={}", share.key);
        Some(CastStudyStatus {
            explainer_id: share.explainer_id.clone(),
            title: share.title.clone(),
            qr_svg: render_qr_svg(&url),
            url,
            followers: self.study_followers.load(Ordering::SeqCst),
            pulse: self.study_pulse.summary(),
        })
    }

    fn reset_settle_state(&mut self) {
        if let Some(handle) = self.settle_timer.take() {
            handle.abort();
        }
        self.settle_generation = self.settle_generation.wrapping_add(1);
        self.last_frame_snapshot = None;
        self.last_settled_sig = None;
        self.pending_settle_seq = None;
        self.pending_candidate_sig = None;
        self.first_pending_change_at = None;
        self.last_change_at = None;
    }

    fn status(&self) -> CastStatus {
        CastStatus {
            running: self.running,
            display_name: self.display_name.clone(),
            port: self.port,
            lan_ip: self.lan_ip.clone(),
            url: self.url.clone(),
            https_url: self.https_url.clone(),
            loopback_base_url: self.loopback_base_url.clone(),
            stream_token: self.stream_token.clone(),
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
            trusted_device_count: self.trusted_devices.len(),
            airplay_policy: self.airplay_policy,
            study: self.study_status(),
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
    active_webrtc: tokio::sync::Mutex<Option<crate::cast_webrtc::WebRtcCastSession>>,
    webrtc_generation: Arc<AtomicU64>,
    tls_acceptor: Arc<RwLock<Option<TlsAcceptor>>>,
    event_tx: broadcast::Sender<AppEvent>,
    latest_settled_tx: watch::Sender<Option<CastSnapshot>>,
    _latest_settled_keepalive: watch::Receiver<Option<CastSnapshot>>,
    hot_updates: Mutex<Option<Arc<crate::hot_update::HotBundleManager>>>,
    live_frame_tx: watch::Sender<Option<Arc<LiveFrame>>>,
    _live_frame_keepalive: watch::Receiver<Option<Arc<LiveFrame>>>,
    transcript_tx: broadcast::Sender<CastTranscriptEvent>,
    deck_state_tx: watch::Sender<Option<DeckState>>,
    _deck_state_keepalive: watch::Receiver<Option<DeckState>>,
    coach_cue_tx: watch::Sender<Option<CoachCue>>,
    sender_gone_tx: watch::Sender<u64>,
    study_revision_tx: watch::Sender<Option<u64>>,
    study_position_tx: watch::Sender<Option<StudyPosition>>,
    study_followers: Arc<AtomicUsize>,
    tokio_handle: Mutex<Option<tokio::runtime::Handle>>,
}

impl CastReceiver {
    pub fn new(snapshots_dir: PathBuf, event_tx: broadcast::Sender<AppEvent>) -> Self {
        let tls_dir = snapshots_dir
            .parent()
            .unwrap_or(snapshots_dir.as_path())
            .join("cast_tls");
        Self::with_tls_dir(snapshots_dir, tls_dir, event_tx)
    }

    pub fn with_tls_dir(
        snapshots_dir: PathBuf,
        tls_dir: PathBuf,
        event_tx: broadcast::Sender<AppEvent>,
    ) -> Self {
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
        let (live_frame_tx, live_frame_rx) = watch::channel(None);
        let (transcript_tx, _) = broadcast::channel(64);
        let (deck_state_tx, deck_state_rx) = watch::channel(None);
        let (coach_cue_tx, _) = watch::channel(None);
        let trusted_devices_path = tls_dir
            .parent()
            .unwrap_or(tls_dir.as_path())
            .join(TRUSTED_DEVICES_FILENAME);
        let trusted_devices = load_trusted_devices(&trusted_devices_path);
        let study_followers = Arc::new(AtomicUsize::new(0));
        Self {
            inner: Arc::new(Mutex::new(CastInner {
                running: false,
                display_name: default_cast_display_name(),
                port: None,
                lan_ip: None,
                url: None,
                https_url: None,
                loopback_base_url: None,
                stream_token: None,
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
                last_capture_sig: None,
                last_frame_snapshot: None,
                settle_delay,
                max_settle_wait,
                last_settled_sig: None,
                pending_settle_seq: None,
                pending_candidate_sig: None,
                first_pending_change_at: None,
                last_change_at: None,
                settle_generation: 0,
                settle_timer: None,
                snapshots_dir,
                snapshots_generation: 0,
                tls_dir,
                trusted_devices_path,
                trusted_devices,
                tls_cert_der: None,
                snapshots: VecDeque::with_capacity(MAX_CAST_SNAPSHOTS),
                airplay_ready: false,
                dial_ready: false,
                airplay_policy: AirPlayTrustPolicy::default(),
                airplay_bridge_bin_override: None,
                dnssd_bin_override: None,
                study: None,
                study_revision: 0,
                study_followers: Arc::clone(&study_followers),
                study_pulse: StudyPulseState::default(),
            })),
            runtime: tokio::sync::Mutex::new(None),
            active_webrtc: tokio::sync::Mutex::new(None),
            webrtc_generation: Arc::new(AtomicU64::new(0)),
            tls_acceptor: Arc::new(RwLock::new(None)),
            event_tx,
            latest_settled_tx,
            _latest_settled_keepalive: latest_settled_rx,
            hot_updates: Mutex::new(None),
            live_frame_tx,
            _live_frame_keepalive: live_frame_rx,
            transcript_tx,
            deck_state_tx,
            _deck_state_keepalive: deck_state_rx,
            coach_cue_tx,
            sender_gone_tx: watch::channel(0).0,
            study_revision_tx: watch::channel(None).0,
            study_position_tx: watch::channel(None).0,
            study_followers,
            tokio_handle: Mutex::new(tokio::runtime::Handle::try_current().ok()),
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

    /// Returns the active self-signed X.509 certificate in DER format, when TLS is active.
    pub fn tls_cert_der(&self) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tls_cert_der
            .clone()
    }

    fn subscribe_live_frame(&self) -> watch::Receiver<Option<Arc<LiveFrame>>> {
        self.live_frame_tx.subscribe()
    }

    fn verify_stream_token(&self, supplied: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.running {
            return false;
        }
        let Some(expected) = guard.stream_token.as_deref() else {
            return false;
        };
        let clean = supplied.trim();
        !clean.is_empty() && constant_time_eq(clean.as_bytes(), expected.as_bytes())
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

    /// Subscribes to live spoken think-aloud transcripts sent via `POST /api/cast/transcript`.
    pub fn subscribe_transcript(&self) -> broadcast::Receiver<CastTranscriptEvent> {
        self.transcript_tx.subscribe()
    }

    /// Ingests a spoken think-aloud transcript from a sender device (or local mic bridge).
    pub fn ingest_transcript(
        &self,
        device_name: &str,
        source: &str,
        text: &str,
        is_final: bool,
        started_at_ms: i64,
        ended_at_ms: i64,
    ) -> Result<CastTranscriptEvent, ApiError> {
        let cleaned: String = text
            .trim()
            .chars()
            .filter(|c| !c.is_control() || *c == ' ')
            .take(2000)
            .collect();
        if cleaned.is_empty() {
            return Err(ApiError::bad_request("empty transcript text"));
        }
        let now = now_millis();
        let start = if started_at_ms > 0 { started_at_ms } else { now };
        let end = if ended_at_ms >= start { ended_at_ms } else { now.max(start) };
        let src = if source.trim().is_empty() {
            "cast_sender".to_string()
        } else {
            source.trim().chars().take(32).collect()
        };
        let ev = CastTranscriptEvent {
            device_name: sanitize_device_name(device_name),
            source: src,
            text: cleaned,
            is_final,
            started_at_ms: start,
            ended_at_ms: end,
        };
        let _ = self.transcript_tx.send(ev.clone());
        Ok(ev)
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
        let old_paths = self.take_snapshots_for_dir_switch(next_dir);
        remove_snapshot_files(old_paths);
    }

    /// Switches the active profile's snapshot directory under `CastInner`, returning the
    /// previously buffered snapshot file paths so callers can delete them outside the lock.
    pub fn take_snapshots_for_dir_switch(&self, next_dir: PathBuf) -> Vec<PathBuf> {
        let (old_paths, status) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.snapshots_generation = guard.snapshots_generation.wrapping_add(1);
            let old_paths: Vec<PathBuf> = guard
                .snapshots
                .drain(..)
                .map(|s| PathBuf::from(s.path))
                .collect();
            guard.snapshots_dir = next_dir;
            // The shared lesson belongs to the learner being left.
            guard.study = None;
            guard.study_pulse.clear();
            self.study_revision_tx.send_replace(None);
            self.study_position_tx.send_replace(None);
            guard.last_frame = None;
            guard.last_capture_at = None;
            guard.last_capture_sig = None;
            guard.connected_device = None;
            guard.reset_settle_state();
            (old_paths, guard.status())
        };
        self.live_frame_tx.send_replace(None);
        self.latest_settled_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        old_paths
    }

    fn publish_airplay_ready_transition(&self, airplay_ready: bool) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running || guard.airplay_ready == airplay_ready {
                return;
            }
            guard.airplay_ready = airplay_ready;
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    async fn monitor_airplay_and_discovery_liveness(
        &self,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) {
        let rt_handles = {
            let rt_guard = self.runtime.lock().await;
            rt_guard.as_ref().map(|rt| {
                (
                    Arc::clone(&rt.discovery),
                    Arc::clone(&rt.airplay_sidecar),
                    Arc::clone(&rt.airplay_watchdog),
                    rt.airplay_socket_path.clone(),
                    rt.no_discovery,
                )
            })
        };
        let Some((disc, sidecar_arc, watchdog_arc, sock_path, no_discovery)) = rt_handles else {
            return;
        };
        if no_discovery {
            return;
        }

        let (running, lan_ip, airplay_policy, display_name, mac_address, bin_override) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (
                guard.running,
                guard.lan_ip.clone(),
                guard.airplay_policy,
                guard.display_name.clone(),
                guard.mac_address.clone(),
                guard.airplay_bridge_bin_override.clone(),
            )
        };
        if !running {
            return;
        }
        let Some(lan_ip) = lan_ip else {
            return;
        };

        let mut wd = watchdog_arc.lock().await;
        let mut sc = sidecar_arc.lock().await;

        if let Some(child) = sc.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    if wd
                        .sidecar_started_at
                        .is_some_and(|t| t.elapsed() >= LIVENESS_STABLE_RESET_AFTER)
                    {
                        wd.sidecar_restarts = 0;
                    }
                }
                Ok(Some(status)) => {
                    tracing::warn!(status = ?status, "didactum-airplay-bridge sidecar exited unexpectedly");
                    *sc = None;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to poll didactum-airplay-bridge sidecar");
                    *sc = None;
                }
            }
        }

        if airplay_policy == AirPlayTrustPolicy::Disabled {
            if let Some(child) = sc.take() {
                terminate_children_gracefully(vec![child], AIRPLAY_BRIDGE_SIGTERM_GRACE).await;
            }
        } else if wd.sidecar_expected && !wd.sidecar_fallen_back && sc.is_none() {
            self.publish_airplay_ready_transition(false);
            if wd.sidecar_restarts < MAX_SIDECAR_RESTART_ATTEMPTS {
                wd.sidecar_restarts += 1;
                let respawned = sock_path.as_deref().and_then(|sock| {
                    let bin = resolve_airplay_bridge_binary(bin_override.as_deref())?;
                    spawn_airplay_bridge_sidecar(&bin, &display_name, sock, &mac_address)
                });
                if let Some(mut new_child) = respawned {
                    if sleep_or_shutdown(SIDECAR_RESPAWN_SETTLE_DELAY, shutdown_rx).await {
                        terminate_children_gracefully(vec![new_child], AIRPLAY_BRIDGE_SIGTERM_GRACE)
                            .await;
                        return;
                    }
                    match new_child.try_wait() {
                        Ok(None) => {
                            tracing::info!(
                                attempt = wd.sidecar_restarts,
                                "recovered didactum-airplay-bridge sidecar"
                            );
                            *sc = Some(new_child);
                            wd.sidecar_started_at = Some(Instant::now());
                        }
                        Ok(Some(status)) => {
                            tracing::warn!(
                                attempt = wd.sidecar_restarts,
                                status = ?status,
                                "restarted didactum-airplay-bridge exited during settle window"
                            );
                            if wd.sidecar_restarts >= MAX_SIDECAR_RESTART_ATTEMPTS {
                                wd.sidecar_fallen_back = true;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                attempt = wd.sidecar_restarts,
                                error = %err,
                                "failed to verify restarted didactum-airplay-bridge liveness"
                            );
                            if wd.sidecar_restarts >= MAX_SIDECAR_RESTART_ATTEMPTS {
                                wd.sidecar_fallen_back = true;
                            }
                        }
                    }
                } else {
                    wd.sidecar_fallen_back = true;
                }
            } else {
                wd.sidecar_fallen_back = true;
            }

            if wd.sidecar_fallen_back {
                tracing::warn!(
                    restarts = wd.sidecar_restarts,
                    "didactum-airplay-bridge restart bound reached; falling back to AirPlay Photo Bonjour"
                );
            }
        }

        let sidecar_alive = sc.is_some();
        drop(sc);

        let mut d = disc.lock().await;
        let target_advertise_airplay =
            !sidecar_alive && (wd.sidecar_fallen_back || !wd.sidecar_expected);

        if d.advertising_airplay != target_advertise_airplay {
            d.start_or_restart(
                &lan_ip,
                airplay_policy,
                &display_name,
                target_advertise_airplay,
            )
            .await;
            wd.dnssd_started_at = Some(Instant::now());
            wd.dnssd_restarts = 0;
            wd.dnssd_exhausted = false;
            if sleep_or_shutdown(SIDECAR_RESPAWN_SETTLE_DELAY, shutdown_rx).await {
                return;
            }
            let (any_exited, _) = d.reap_dead_dnssd_children();
            if any_exited || d.dnssd_children.len() < d.expected_dnssd_count(airplay_policy) {
                wd.dnssd_restarts = 1;
                if wd.dnssd_restarts >= MAX_DNSSD_RESTART_ATTEMPTS {
                    wd.dnssd_exhausted = true;
                }
            }
        } else {
            let (any_exited, airplay_exited) = d.reap_dead_dnssd_children();
            let missing = d.dnssd_children.len() < d.expected_dnssd_count(airplay_policy);
            if any_exited || missing {
                if airplay_exited || (d.advertising_airplay && !d.has_live_airplay_dnssd()) {
                    self.publish_airplay_ready_transition(false);
                }
                if !wd.dnssd_exhausted {
                    if wd.dnssd_restarts < MAX_DNSSD_RESTART_ATTEMPTS {
                        wd.dnssd_restarts += 1;
                        tracing::warn!(
                            attempt = wd.dnssd_restarts,
                            "restarting exited dns-sd advertisement"
                        );
                        let adv = d.advertising_airplay;
                        d.start_or_restart(
                            &lan_ip,
                            airplay_policy,
                            &display_name,
                            adv,
                        )
                        .await;
                        wd.dnssd_started_at = Some(Instant::now());
                        if sleep_or_shutdown(SIDECAR_RESPAWN_SETTLE_DELAY, shutdown_rx).await {
                            return;
                        }
                        let (died_fast, _) = d.reap_dead_dnssd_children();
                        if (died_fast
                            || d.dnssd_children.len() < d.expected_dnssd_count(airplay_policy))
                            && wd.dnssd_restarts >= MAX_DNSSD_RESTART_ATTEMPTS
                        {
                            wd.dnssd_exhausted = true;
                            tracing::warn!(
                                restarts = wd.dnssd_restarts,
                                "dns-sd restart bound reached; marking AirPlay unavailable"
                            );
                        }
                    } else {
                        wd.dnssd_exhausted = true;
                        tracing::warn!(
                            restarts = wd.dnssd_restarts,
                            "dns-sd restart bound reached; marking AirPlay unavailable"
                        );
                    }
                }
            } else if wd
                .dnssd_started_at
                .is_some_and(|t| t.elapsed() >= LIVENESS_STABLE_RESET_AFTER)
            {
                wd.dnssd_restarts = 0;
            }
        }

        let actual_airplay_ready = if airplay_policy == AirPlayTrustPolicy::Disabled {
            false
        } else if sidecar_alive {
            true
        } else if wd.sidecar_fallen_back || !wd.sidecar_expected {
            #[cfg(target_os = "macos")]
            {
                d.advertising_airplay && d.has_live_airplay_dnssd()
            }
            #[cfg(not(target_os = "macos"))]
            {
                true
            }
        } else {
            false
        };
        drop(d);
        drop(wd);
        self.publish_airplay_ready_transition(actual_airplay_ready);
    }

    /// Shared helper to restart discovery (`dns-sd` + SSDP) and optionally the AirPlay sidecar
    /// when display name, AirPlay policy, or primary LAN IP changes while running.
    async fn restart_discovery_and_airplay(
        &self,
        ip: &str,
        policy: AirPlayTrustPolicy,
        display_name: &str,
        mac_address: &str,
        bin_override: Option<&Path>,
        restart_sidecar: bool,
    ) -> Option<(bool, bool)> {
        let rt_handles = {
            let rt_guard = self.runtime.lock().await;
            rt_guard.as_ref().map(|rt| {
                (
                    Arc::clone(&rt.discovery),
                    Arc::clone(&rt.airplay_sidecar),
                    Arc::clone(&rt.airplay_watchdog),
                    rt.airplay_socket_path.clone(),
                    rt.no_discovery,
                )
            })
        };
        let (disc, sidecar_arc, watchdog_arc, sock_path, no_discovery) = rt_handles?;
        let mut wd = watchdog_arc.lock().await;
        let advertise_airplay = if restart_sidecar {
            let adv = restart_airplay_sidecar(
                &sidecar_arc,
                bin_override,
                display_name,
                sock_path.as_deref(),
                mac_address,
                policy,
                no_discovery,
            )
            .await;
            let expected = policy != AirPlayTrustPolicy::Disabled
                && !no_discovery
                && sock_path.is_some()
                && resolve_airplay_bridge_binary(bin_override).is_some();
            wd.sidecar_expected = expected;
            wd.sidecar_restarts = 0;
            wd.sidecar_fallen_back = expected && adv;
            wd.sidecar_started_at = (!adv).then(Instant::now);
            adv
        } else {
            let mut sc = sidecar_arc.lock().await;
            let sidecar_alive = if let Some(child) = sc.as_mut() {
                if child.try_wait().ok().flatten().is_some() {
                    *sc = None;
                    false
                } else {
                    true
                }
            } else {
                false
            };
            !sidecar_alive
        };
        wd.dnssd_restarts = 0;
        wd.dnssd_exhausted = false;
        wd.dnssd_started_at = (!no_discovery).then(Instant::now);
        let mut d = disc.lock().await;
        Some(
            d.start_or_restart(ip, policy, display_name, advertise_airplay)
                .await,
        )
    }

    /// Updates the advertised display name (e.g. `"Didactum Sephira"`, max 48 chars, fallback
    /// [`default_cast_display_name`]). Updates `/api/cast/info`, DIAL `<friendlyName>`, and if currently running,
    /// cleanly restarts `didactum-airplay-bridge` (if active) and Bonjour with the new name.
    pub async fn set_display_name(&self, name: &str) -> CastStatus {
        let sanitized = sanitize_display_name(name);
        let restart_params = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = guard.display_name != sanitized;
            guard.display_name = sanitized.clone();
            if changed && guard.running {
                guard.lan_ip.clone().map(|ip| {
                    (
                        ip,
                        guard.airplay_policy,
                        guard.mac_address.clone(),
                        guard.airplay_bridge_bin_override.clone(),
                    )
                })
            } else {
                None
            }
        };

        if let Some((ip, airplay_policy, mac_address, bin_override)) = restart_params {
            if let Some((airplay_ready, dial_ready)) = self
                .restart_discovery_and_airplay(
                    &ip,
                    airplay_policy,
                    &sanitized,
                    &mac_address,
                    bin_override.as_deref(),
                    true,
                )
                .await
            {
                let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                guard.airplay_ready = airplay_ready;
                guard.dial_ready = dial_ready;
            }
        }

        let status = self.status();
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        status
    }

    /// Starts the LAN Cast Receiver (Dual HTTP/TLS-Peek Web Cast + AirPlay HTTP + Bonjour +
    /// DIAL/SSDP + dedicated loopback MJPEG/thumbnail server). Idempotent when already running.
    pub async fn start(self: &Arc<Self>, port: Option<u16>) -> Result<CastStatus, ApiError> {
        let mut rt_guard = self.runtime.lock().await;
        if rt_guard.is_some() {
            return Ok(self.status());
        }

        let (
            device_uuid,
            mac_address,
            tls_dir,
            airplay_policy,
            display_name,
            bin_override,
            dnssd_bin_override,
            snapshots_dir,
            keep_snapshots,
        ) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let keep: Vec<PathBuf> = guard.snapshots.iter().map(|s| PathBuf::from(&s.path)).collect();
            (
                guard.device_uuid.clone(),
                guard.mac_address.clone(),
                guard.tls_dir.clone(),
                guard.airplay_policy,
                guard.display_name.clone(),
                guard.airplay_bridge_bin_override.clone(),
                guard.dnssd_bin_override.clone(),
                guard.snapshots_dir.clone(),
                keep,
            )
        };

        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&snapshots_dir);
            sweep_orphan_snapshots(&snapshots_dir, &keep_snapshots);
        })
        .await;

        let listener = bind_lan_listener(port, &tls_dir).await?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| ApiError::internal(format!("failed to read cast listener address: {e}")))?;
        let bound_port = local_addr.port();
        let bound_unspecified = local_addr.ip().is_unspecified();

        let lan_ip = match local_addr.ip() {
            IpAddr::V4(v4) if !v4.is_unspecified() => v4.to_string(),
            _ => detect_lan_ipv4().to_string(),
        };

        let loopback_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| {
                ApiError::unavailable(format!(
                    "Could not start the Cast loopback preview server: {e}"
                ))
            })?;
        let loopback_port = loopback_listener
            .local_addr()
            .map_err(|e| ApiError::internal(format!("failed to read loopback port: {e}")))?
            .port();
        let loopback_base_url = format!("http://127.0.0.1:{loopback_port}");

        let (pin, session_token, stream_token) = {
            let mut rng = rand::thread_rng();
            let pin = format!("{:06}", rng.gen_range(0u32..1_000_000));
            let token_bytes: [u8; 8] = rng.gen();
            let stream_bytes: [u8; 32] = rng.gen();
            (pin, hex::encode(token_bytes), hex::encode(stream_bytes))
        };

        let tls_dir_for_mint = tls_dir.clone();
        let lan_ip_for_mint = lan_ip.clone();
        let tls_identity = tokio::task::spawn_blocking(move || {
            ensure_tls_identity(&tls_dir_for_mint, &lan_ip_for_mint)
        })
        .await
        .map_err(|e| format!("TLS cert task join error: {e}"))
        .and_then(|res| res);

        let (tls_acceptor_val, tls_cert_der) = match tls_identity {
            Ok((cert_der, key_der)) => match build_tls_acceptor(&cert_der, &key_der) {
                Ok(acceptor) => (Some(acceptor), Some(cert_der)),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to configure rustls TLS acceptor for Cast");
                    (None, None)
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "failed to mint self-signed TLS certificate for Cast");
                (None, None)
            }
        };

        let https_url = tls_acceptor_val
            .as_ref()
            .map(|_| format!("https://{lan_ip}:{bound_port}/cast?pin={pin}"));
        {
            let mut slot = self
                .tls_acceptor
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = tls_acceptor_val;
        }

        let cast_url = format!("http://{lan_ip}:{bound_port}/cast?pin={pin}");
        let qr_svg = render_qr_svg(&cast_url);

        let no_discovery = std::env::var(ENV_CAST_NO_DISCOVERY)
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));

        let (sse_stop_tx, sse_stop_rx) = watch::channel(false);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let active_tasks = Arc::new(ConnectionTaskRegistry::new());
        let active_sse_clients = Arc::new(AtomicUsize::new(0));

        let receiver_for_http = Arc::clone(self);
        let http_shutdown = shutdown_rx.clone();
        let http_sse_stop = sse_stop_rx.clone();
        let http_tasks = Arc::clone(&active_tasks);
        let http_sse_clients = Arc::clone(&active_sse_clients);
        let http_task = tokio::spawn(async move {
            run_http_server(
                listener,
                receiver_for_http,
                http_shutdown,
                http_sse_stop,
                http_tasks,
                http_sse_clients,
            )
            .await;
        });

        let receiver_for_loopback = Arc::clone(self);
        let loopback_shutdown = shutdown_rx.clone();
        let loopback_tasks = Arc::clone(&active_tasks);
        let loopback_task = tokio::spawn(async move {
            run_loopback_server(
                loopback_listener,
                loopback_port,
                receiver_for_loopback,
                loopback_shutdown,
                loopback_tasks,
            )
            .await;
        });

        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            *self
                .tokio_handle
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(rt);
        }

        let airplay_bridge = if let Some(data_dir) = tls_dir.parent() {
            match crate::airplay_bridge::AirPlayBridgeServer::start(data_dir, Arc::clone(self))
                .await
            {
                Ok(server) => Some(server),
                Err(err) => {
                    tracing::warn!(error = %err, "local AirPlay ingest socket not started");
                    None
                }
            }
        } else {
            None
        };
        let airplay_socket_path = airplay_bridge.as_ref().map(|s| s.socket_path().to_path_buf());

        let resolved_bin = if airplay_policy != AirPlayTrustPolicy::Disabled
            && !no_discovery
            && airplay_socket_path.is_some()
        {
            resolve_airplay_bridge_binary(bin_override.as_deref())
        } else {
            None
        };
        let sidecar_expected = resolved_bin.is_some();
        let airplay_sidecar_child = resolved_bin.and_then(|bin| {
            airplay_socket_path
                .as_deref()
                .and_then(|sock_path| spawn_airplay_bridge_sidecar(&bin, &display_name, sock_path, &mac_address))
        });
        let advertise_airplay = airplay_sidecar_child.is_none();
        let airplay_sidecar = Arc::new(tokio::sync::Mutex::new(airplay_sidecar_child));
        let airplay_watchdog = Arc::new(tokio::sync::Mutex::new(AirPlayWatchdogState {
            sidecar_expected,
            sidecar_fallen_back: sidecar_expected && advertise_airplay,
            sidecar_restarts: 0,
            sidecar_started_at: (!advertise_airplay).then(Instant::now),
            dnssd_exhausted: false,
            dnssd_restarts: 0,
            dnssd_started_at: (!no_discovery).then(Instant::now),
        }));

        let discovery = Arc::new(tokio::sync::Mutex::new(DiscoveryRuntime {
            ssdp_shutdown_tx: None,
            ssdp_task: None,
            dnssd_children: Vec::new(),
            dnssd_bin_override,
            advertising_airplay: advertise_airplay,
            no_discovery,
            bound_port,
            device_uuid,
            mac_address,
        }));
        let (airplay_ready, dial_ready) = {
            let mut disc = discovery.lock().await;
            disc.start_or_restart(&lan_ip, airplay_policy, &display_name, advertise_airplay)
                .await
        };

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.running = true;
            guard.port = Some(bound_port);
            guard.lan_ip = Some(lan_ip);
            guard.url = Some(cast_url);
            guard.https_url = https_url;
            guard.loopback_base_url = Some(loopback_base_url);
            guard.stream_token = Some(stream_token);
            guard.tls_cert_der = tls_cert_der;
            guard.pin = Some(pin);
            guard.session_token = Some(session_token);
            guard.qr_svg = Some(qr_svg);
            guard.airplay_ready = airplay_ready;
            guard.dial_ready = dial_ready;
            guard.status()
        };

        let lan_ip_monitor_task = if bound_unspecified || !no_discovery {
            let rx_mon = Arc::clone(self);
            let mut mon_shutdown = shutdown_rx.clone();
            let tick_interval = if !no_discovery {
                AIRPLAY_LIVENESS_POLL_INTERVAL
            } else {
                LAN_IP_POLL_INTERVAL
            };
            Some(tokio::spawn(async move {
                let mut last_lan_ip_check = Instant::now();
                loop {
                    tokio::select! {
                        _ = mon_shutdown.changed() => {
                            if *mon_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(tick_interval) => {
                            if *mon_shutdown.borrow() {
                                break;
                            }
                            if !no_discovery {
                                rx_mon.monitor_airplay_and_discovery_liveness(&mut mon_shutdown).await;
                            }
                            if *mon_shutdown.borrow() {
                                break;
                            }
                            if bound_unspecified && last_lan_ip_check.elapsed() >= LAN_IP_POLL_INTERVAL {
                                last_lan_ip_check = Instant::now();
                                let detected = tokio::task::spawn_blocking(detect_lan_ipv4)
                                    .await
                                    .unwrap_or(Ipv4Addr::LOCALHOST)
                                    .to_string();
                                let current = rx_mon
                                    .inner
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .lan_ip
                                    .clone();
                                if current.as_deref() != Some(detected.as_str()) {
                                    if let Err(err) = rx_mon.apply_lan_ip_change(detected).await {
                                        tracing::warn!(error = %err, "failed to auto-heal Cast LAN IP drift");
                                    }
                                }
                            }
                        }
                    }
                }
            }))
        } else {
            None
        };

        *rt_guard = Some(RunningRuntime {
            sse_stop_tx,
            shutdown_tx,
            http_task,
            loopback_task,
            lan_ip_monitor_task,
            active_tasks,
            active_sse_clients,
            discovery,
            airplay_bridge,
            airplay_sidecar,
            airplay_watchdog,
            airplay_socket_path,
            no_discovery,
        });

        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        Ok(status)
    }

    /// Recomputes Cast URLs, QR SVG, TLS cert SAN (if TLS active), restarts Bonjour/SSDP ads,
    /// and emits `AppEvent::CastStatus` whenever the host's primary LAN IP changes (e.g., wake
    /// from sleep or Wi-Fi network switch). Returns `Ok(true)` if the IP changed.
    pub async fn apply_lan_ip_change(&self, new_ip: String) -> Result<bool, ApiError> {
        let trimmed = new_ip.trim().to_string();
        if trimmed.parse::<IpAddr>().is_err() {
            return Err(ApiError::bad_request(format!("invalid LAN IP '{trimmed}'")));
        }

        let (bound_port, pin, tls_dir, tls_was_active, airplay_policy, display_name, mac_address) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running {
                return Ok(false);
            }
            if guard.lan_ip.as_deref() == Some(trimmed.as_str()) {
                return Ok(false);
            }
            let Some(port) = guard.port else {
                return Ok(false);
            };
            let Some(pin) = guard.pin.clone() else {
                return Ok(false);
            };
            (
                port,
                pin,
                guard.tls_dir.clone(),
                guard.https_url.is_some(),
                guard.airplay_policy,
                guard.display_name.clone(),
                guard.mac_address.clone(),
            )
        };

        let (next_acceptor, next_cert_der) = if tls_was_active {
            let dir_for_mint = tls_dir.clone();
            let ip_for_mint = trimmed.clone();
            let minted = tokio::task::spawn_blocking(move || {
                ensure_tls_identity(&dir_for_mint, &ip_for_mint)
            })
            .await
            .map_err(|e| format!("TLS cert task join error: {e}"))
            .and_then(|res| res);
            match minted {
                Ok((cert_der, key_der)) => match build_tls_acceptor(&cert_der, &key_der) {
                    Ok(acceptor) => (Some(acceptor), Some(cert_der)),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to rebuild rustls TLS acceptor after LAN IP change");
                        (None, None)
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "failed to re-mint TLS cert after LAN IP change");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let cast_url = format!("http://{trimmed}:{bound_port}/cast?pin={pin}");
        let https_url = next_acceptor
            .as_ref()
            .map(|_| format!("https://{trimmed}:{bound_port}/cast?pin={pin}"));
        let qr_svg = render_qr_svg(&cast_url);

        if tls_was_active {
            let mut slot = self
                .tls_acceptor
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = next_acceptor;
        }

        let Some((airplay_ready, dial_ready)) = self
            .restart_discovery_and_airplay(
                &trimmed,
                airplay_policy,
                &display_name,
                &mac_address,
                None,
                false,
            )
            .await
        else {
            return Ok(false);
        };

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running {
                return Ok(false);
            }
            guard.lan_ip = Some(trimmed);
            guard.url = Some(cast_url);
            guard.https_url = https_url;
            guard.qr_svg = Some(qr_svg);
            if tls_was_active {
                guard.tls_cert_der = next_cert_der;
            }
            guard.airplay_ready = airplay_ready;
            guard.dial_ready = dial_ready;
            guard.status()
        };

        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        Ok(true)
    }

    /// Stops the LAN Cast Receiver, notifying active SSE clients before cutting sockets, aborting
    /// every active HTTP/SSE/MJPEG task, sending graceful `SIGTERM` to `dns-sd` children, and
    /// resetting all live session state cleanly.
    /// Accepts a WebRTC LAN SDP offer from the Cast sender page (`scripts/cast-sender.html`, via
    /// `POST /api/cast/webrtc/offer`), starts a pure-Rust `str0m` H.264 receiver wired directly
    /// into Apple `VideoToolbox` -> [`CastReceiver::ingest_decoded_frame`], and returns the SDP
    /// answer string. Stopping the CastReceiver cleanly sends `{"type":"stop"}` over the
    /// DataChannel and tears down the UDP session.
    pub async fn accept_webrtc_offer(
        self: &Arc<Self>,
        offer_sdp: &str,
        device_name: &str,
    ) -> Result<String, ApiError> {
        let local_ip: IpAddr = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running {
                return Err(ApiError::conflict("cast receiver is not running"));
            }
            guard
                .lan_ip
                .as_deref()
                .and_then(|s| s.parse::<IpAddr>().ok())
                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        };

        let my_gen = self.webrtc_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let clean_name = sanitize_device_name(device_name);
        let receiver_for_frames = Arc::clone(self);
        let name_for_frames = clean_name.clone();
        let gen_for_frames = Arc::clone(&self.webrtc_generation);
        let decoder = crate::video_decode::DedicatedH264Decoder::spawn(
            "webrtc",
            move |jpeg, w, h| {
                if gen_for_frames.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                receiver_for_frames.ingest_decoded_frame(&name_for_frames, jpeg, Some(w), Some(h));
            },
        )
        .map_err(|e| ApiError::internal(format!("failed to initialize H.264 decoder: {e}")))?;
        let decoder = Arc::new(decoder);

        let on_annexb: crate::cast_webrtc::AnnexBCallback = Arc::new(move |annexb: &[u8]| {
            decoder.try_push_annexb(annexb.to_vec());
        });
        let receiver_for_stop = Arc::clone(self);
        let gen_for_stop = Arc::clone(&self.webrtc_generation);
        let on_remote_stop: crate::cast_webrtc::RemoteStopCallback = Arc::new(move || {
            if gen_for_stop.load(Ordering::SeqCst) == my_gen {
                receiver_for_stop.mark_disconnected();
            }
        });

        let (session, answer_sdp) = crate::cast_webrtc::WebRtcCastSession::accept_offer(
            offer_sdp,
            local_ip,
            on_annexb,
            on_remote_stop,
        )
        .map_err(ApiError::bad_request)?;

        let prev = {
            let mut slot = self.active_webrtc.lock().await;
            if self.webrtc_generation.load(Ordering::SeqCst) != my_gen {
                drop(slot);
                let mut stale = session;
                stale.stop().await;
                return Err(ApiError::conflict("superseded by a newer WebRTC cast offer"));
            }
            slot.replace(session)
        };
        if let Some(mut old) = prev {
            old.stop().await;
        }
        Ok(answer_sdp)
    }

    pub async fn stop(&self) -> CastStatus {
        self.webrtc_generation.fetch_add(1, Ordering::SeqCst);
        // Notify & close any active WebRTC LAN session (sends `{"type":"stop"}` over DataChannel).
        let webrtc_session = {
            let mut slot = self.active_webrtc.lock().await;
            slot.take()
        };
        if let Some(mut session) = webrtc_session {
            session.stop().await;
        }
        let runtime = {
            let mut rt_guard = self.runtime.lock().await;
            rt_guard.take()
        };
        if let Some(rt) = runtime {
            // (a) Broadcast `"stop"` on SSE `/api/cast/events` BEFORE cutting sockets, and wait
            // up to 50ms for flush so Chromebook/browser senders call `track.stop()` immediately.
            let had_sse_clients = rt.active_sse_clients.load(Ordering::SeqCst) > 0;
            let _ = rt.sse_stop_tx.send(true);
            if had_sse_clients {
                tokio::time::sleep(STOP_SSE_FLUSH_TIMEOUT).await;
            }

            // (b) Cut listeners and abort EVERY spawned HTTP/TLS/loopback/SSE/MJPEG task so zero
            // tasks survive `stop()`.
            let _ = rt.shutdown_tx.send(true);
            if let Some(mut mon) = rt.lan_ip_monitor_task {
                if timeout(Duration::from_millis(700), &mut mon).await.is_err() {
                    mon.abort();
                    let _ = mon.await;
                }
            }
            rt.http_task.abort();
            let _ = rt.http_task.await;
            rt.loopback_task.abort();
            let _ = rt.loopback_task.await;
            rt.active_tasks.abort_all_and_drain().await;

            // (c1) Gracefully SIGTERM didactum-airplay-bridge BEFORE stopping the Unix socket
            // server so `_airplay._tcp` + `_raop._tcp` withdraw cleanly via Bonjour goodbye.
            let sidecar = {
                let mut sc = rt.airplay_sidecar.lock().await;
                sc.take()
            };
            if let Some(child) = sidecar {
                terminate_children_gracefully(vec![child], AIRPLAY_BRIDGE_SIGTERM_GRACE).await;
            }

            // (c2) Stop local AirPlay ingest bridge socket if active.
            if let Some(bridge) = rt.airplay_bridge {
                bridge.stop().await;
            }

            // (c3) Graceful `dns-sd` goodbye (`SIGTERM` + 150ms grace before `SIGKILL`).
            let mut disc = rt.discovery.lock().await;
            disc.stop_all().await;
        }
        {
            let mut slot = self
                .tls_acceptor
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = None;
        }

        // (d) Total session state reset on `stop()`.
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.running = false;
            guard.port = None;
            guard.lan_ip = None;
            guard.url = None;
            guard.https_url = None;
            guard.loopback_base_url = None;
            guard.stream_token = None;
            guard.tls_cert_der = None;
            guard.pin = None;
            guard.session_token = None;
            guard.qr_svg = None;
            guard.study = None;
            guard.study_pulse.clear();
            self.study_revision_tx.send_replace(None);
            self.study_position_tx.send_replace(None);
            guard.connected_device = None;
            guard.last_frame = None;
            guard.frame_seq = 0;
            guard.last_capture_at = None;
            guard.last_capture_sig = None;
            guard.airplay_ready = false;
            guard.dial_ready = false;
            guard.reset_settle_state();
            guard.status()
        };
        self.live_frame_tx.send_replace(None);
        self.latest_settled_tx.send_replace(None);
        self.publish_coach_cue(None);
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
            data_base64: base64::engine::general_purpose::STANDARD.encode(f.bytes.as_slice()),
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

    fn lookup_snapshot(&self, id: &str) -> Result<CastSnapshot, ApiError> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .snapshots
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("cast snapshot '{id}' not found")))
    }

    pub fn get_snapshot(&self, id: &str) -> Result<(CastSnapshot, Vec<u8>), ApiError> {
        let snap = self.lookup_snapshot(id)?;
        read_snapshot_file(snap)
    }

    /// Reads a captured snapshot's bytes off Tokio worker threads and outside the `CastInner` mutex.
    pub async fn get_snapshot_async(&self, id: &str) -> Result<(CastSnapshot, Vec<u8>), ApiError> {
        let snap = self.lookup_snapshot(id)?;
        tokio::task::spawn_blocking(move || read_snapshot_file(snap))
            .await
            .map_err(|e| ApiError::internal(format!("cast snapshot read task failed: {e}")))?
    }

    fn prepare_capture_now_locked(&self) -> Result<(PendingSnapshotWrite, u32, u8), ApiError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = guard
            .last_frame
            .clone()
            .ok_or_else(|| ApiError::bad_request("No cast frame has arrived yet."))?;
        let (_, score, tile_delta) = guard
            .last_capture_sig
            .as_ref()
            .map(|prev| frames_visually_changed(prev, &frame.signature))
            .unwrap_or((true, 64, 255));
        let (_, settled_score, settled_tile_delta) = guard
            .last_settled_sig
            .as_ref()
            .map(|prev| frames_visually_changed(prev, &frame.signature))
            .unwrap_or((true, 64, 255));
        let pending = prepare_snapshot_write_locked(&mut guard, &frame, score, tile_delta, Instant::now());
        Ok((pending, settled_score, settled_tile_delta))
    }

    fn commit_capture_now_locked(
        &self,
        pending: PendingSnapshotWrite,
        settled_score: u32,
        settled_tile_delta: u8,
    ) -> Result<(CastSnapshot, Vec<PathBuf>), PathBuf> {
        let stale_path = pending.full_path.clone();
        let (snap, settled, status, evicted) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Ok(evicted) = commit_snapshot_write_locked(&mut guard, &pending, true) else {
                return Err(stale_path);
            };
            if let Some(handle) = guard.settle_timer.take() {
                handle.abort();
            }
            guard.settle_generation = guard.settle_generation.wrapping_add(1);
            guard.last_frame_snapshot = Some((pending.frame_seq, pending.snap.clone()));
            guard.last_settled_sig = Some(pending.signature);
            guard.pending_settle_seq = None;
            guard.pending_candidate_sig = None;
            guard.first_pending_change_at = None;
            guard.last_change_at = None;
            let mut settled = pending.snap.clone();
            settled.change_score = settled_score;
            settled.tile_max_delta = settled_tile_delta;
            (pending.snap, settled, guard.status(), evicted)
        };
        self.latest_settled_tx.send_replace(Some(settled));
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        Ok((snap, evicted))
    }

    /// Forces an immediate keyframe snapshot of the latest live frame (bypassing cooldown/dHash)
    /// and promotes it immediately as a settled keyframe for Proactive Teacher Sight.
    pub fn capture_now(&self) -> Result<CastSnapshot, ApiError> {
        let (pending, settled_score, settled_tile_delta) = self.prepare_capture_now_locked()?;
        write_snapshot_file(&pending)?;
        match self.commit_capture_now_locked(pending, settled_score, settled_tile_delta) {
            Ok((snap, evicted)) => {
                remove_snapshot_files(evicted);
                Ok(snap)
            }
            Err(stale_path) => {
                remove_snapshot_files(vec![stale_path]);
                Err(ApiError::conflict("cast snapshots were cleared during capture"))
            }
        }
    }

    /// Async counterpart to [`Self::capture_now`] that runs snapshot disk I/O on
    /// `tokio::task::spawn_blocking` outside the `CastInner` mutex.
    pub async fn capture_now_async(&self) -> Result<CastSnapshot, ApiError> {
        let (pending, settled_score, settled_tile_delta) = self.prepare_capture_now_locked()?;
        let pending = tokio::task::spawn_blocking(move || {
            write_snapshot_file(&pending)?;
            Ok::<_, ApiError>(pending)
        })
        .await
        .map_err(|e| ApiError::internal(format!("cast capture task failed: {e}")))??;
        match self.commit_capture_now_locked(pending, settled_score, settled_tile_delta) {
            Ok((snap, evicted)) => {
                if !evicted.is_empty() {
                    let _ = tokio::task::spawn_blocking(move || remove_snapshot_files(evicted)).await;
                }
                Ok(snap)
            }
            Err(stale_path) => {
                let _ = tokio::task::spawn_blocking(move || remove_snapshot_files(vec![stale_path])).await;
                Err(ApiError::conflict("cast snapshots were cleared during capture"))
            }
        }
    }

    fn prepare_clear_snapshots_locked(&self) -> (Vec<PathBuf>, PathBuf, CastStatus) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.snapshots_generation = guard.snapshots_generation.wrapping_add(1);
        let drained = guard
            .snapshots
            .drain(..)
            .map(|s| PathBuf::from(s.path))
            .collect();
        let dir = guard.snapshots_dir.clone();
        guard.last_capture_at = None;
        guard.last_capture_sig = None;
        guard.reset_settle_state();
        let status = guard.status();
        (drained, dir, status)
    }

    fn publish_cleared_snapshots(&self, status: CastStatus) -> CastStatus {
        self.latest_settled_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        status
    }

    /// Deletes all captured snapshots from disk and clears the in-memory ring buffer.
    pub fn clear_snapshots(&self) -> CastStatus {
        let (drained, dir, status) = self.prepare_clear_snapshots_locked();
        remove_cleared_snapshot_files(drained, &dir);
        self.publish_cleared_snapshots(status)
    }

    /// Async counterpart to [`Self::clear_snapshots`] that deletes snapshot files on
    /// `tokio::task::spawn_blocking` outside the `CastInner` mutex.
    pub async fn clear_snapshots_async(&self) -> CastStatus {
        let (drained, dir, status) = self.prepare_clear_snapshots_locked();
        let _ = tokio::task::spawn_blocking(move || remove_cleared_snapshot_files(drained, &dir)).await;
        self.publish_cleared_snapshots(status)
    }

    /// Caches Tier-0 OCR text on an existing in-memory snapshot for fast diversity selection.
    pub fn update_snapshot_ocr(&self, snapshot_id: &str, ocr_text: String) {
        let trimmed = ocr_text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(snap) = guard.snapshots.iter_mut().find(|s| s.id == snapshot_id) {
            snap.ocr_text = Some(trimmed.to_string());
        }
    }

    /// Selects up to `max_count` maximally distinct keyframes across the entire cast session
    /// using greedy max-min spatial dHash + OCR diversity, returning them in chronological order.
    pub fn deck_snapshots_for_session(&self, max_count: usize) -> Option<CastSightSelection> {
        let (device_name, total, selected) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.snapshots.is_empty() {
                return None;
            }
            let total = guard.snapshots.len();
            let all: Vec<CastSnapshot> = guard.snapshots.iter().cloned().collect();
            let device = guard
                .connected_device
                .clone()
                .unwrap_or_else(|| all.last().map(|s| s.device_name.clone()).unwrap_or_else(|| "Cast Device".to_string()));
            let picked = select_diverse_snapshots(&all, max_count);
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

    /// Returns snapshots to attach to a tutor turn when Teacher Sight is active.
    /// Includes the latest snapshot, and up to 2 most recent distinct snapshots when `multi_slide`
    /// is true (e.g., learner asks about "the slides" or "what's on screen").
    pub fn sight_snapshots_for_turn(
        &self,
        multi_slide: bool,
    ) -> Option<CastSightSelection> {
        let (device_name, total, selected, live_fallback) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.sight_enabled || guard.connected_device.is_none() {
                return None;
            }
            if !guard.running && guard.last_frame.is_none() {
                return None;
            }
            if guard.snapshots.is_empty() {
                // t=0 fallback: if a live frame already arrived (before the first disk snapshot
                // or right after clearing snapshots), serve it immediately so "Ask Tutor about
                // this screen" works instantaneously the second casting starts.
                let frame = guard.last_frame.clone()?;
                let device = guard
                    .connected_device
                    .clone()
                    .unwrap_or_else(|| frame.device_name.clone());
                let snap = build_live_frame_snapshot(&frame);
                (device, 1, Vec::new(), Some((snap, frame.bytes.as_ref().clone())))
            } else {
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
                (device, total, picked, None)
            }
        };

        if let Some(live_pair) = live_fallback {
            return Some((device_name, total, vec![live_pair]));
        }

        let mut loaded = Vec::with_capacity(selected.len());
        for snap in selected {
            if let Ok(bytes) = std::fs::read(&snap.path) {
                if !bytes.is_empty() {
                    loaded.push((snap, bytes));
                }
            }
        }
        if loaded.is_empty() {
            // Disk snapshot evicted/missing: fall back to live in-memory frame if present.
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.connected_device.as_ref()?;
            let frame = guard.last_frame.clone()?;
            let snap = build_live_frame_snapshot(&frame);
            return Some((device_name, 1, vec![(snap, frame.bytes.as_ref().clone())]));
        }
        Some((device_name, total, loaded))
    }

    /// Updates the live `<didactum-deck>` state broadcast to paired presenter clickers over SSE.
    pub fn update_deck_state(&self, state: Option<DeckState>) {
        self.deck_state_tx.send_replace(state);
    }

    /// Returns the currently open `<didactum-deck>` state, if any.
    pub fn deck_state(&self) -> Option<DeckState> {
        self.deck_state_tx.borrow().clone()
    }

    /// Subscribes to live `<didactum-deck>` state updates for `/api/cast/events` SSE clients.
    pub fn subscribe_deck_state(&self) -> watch::Receiver<Option<DeckState>> {
        self.deck_state_tx.subscribe()
    }

    /// Shares a sealed study page at `/study`. The link's key survives a change of lesson, so
    /// followers move with the presenter; sharing the same page again changes nothing.
    pub fn publish_study(
        &self,
        explainer_id: &str,
        title: &str,
        filename: &str,
        page: String,
    ) -> Result<CastStatus, ApiError> {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running {
                return Err(ApiError::bad_request("casting is not running"));
            }
            let current = guard.study.clone();
            let same_lesson = current.as_ref().is_some_and(|s| s.explainer_id == explainer_id);
            if same_lesson && current.as_ref().is_some_and(|s| s.page == page) {
                return Ok(guard.status());
            }
            let key = current.map_or_else(
                || format!("{:016x}", rand::thread_rng().gen::<u64>()),
                |s| s.key.clone(),
            );
            guard.study_revision += 1;
            let revision = guard.study_revision;
            guard.study = Some(Arc::new(StudyShare {
                explainer_id: explainer_id.to_string(),
                title: title.to_string(),
                filename: filename.to_string(),
                revision,
                key,
                page,
            }));
            if !same_lesson {
                self.study_position_tx.send_replace(None);
            }
            guard.study_pulse.clear();
            self.study_revision_tx.send_replace(Some(revision));
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        Ok(status)
    }

    /// Stops sharing `explainer_id`, when it is the shared lesson.
    pub fn unpublish_study(&self, explainer_id: &str) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.study.as_ref().is_none_or(|s| s.explainer_id != explainer_id) {
                return;
            }
            guard.study = None;
            guard.study_pulse.clear();
            self.study_revision_tx.send_replace(None);
            self.study_position_tx.send_replace(None);
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    /// The id of the shared lesson.
    pub fn study_explainer_id(&self) -> Option<String> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.study.as_ref().map(|s| s.explainer_id.clone())
    }

    /// Moves followers to the presenter's slide. A deck from any other lesson moves nobody.
    pub fn update_study_position(&self, explainer_id: &str, deck: &DeckState) {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.study.as_ref().is_none_or(|s| s.explainer_id != explainer_id) {
            return;
        }
        let next = Some(StudyPosition {
            slide_index: deck.slide_index,
            build_step: deck.build_step,
        });
        self.study_position_tx.send_if_modified(|current| {
            let changed = *current != next;
            *current = next;
            changed
        });
    }

    fn study_share(&self) -> Option<Arc<StudyShare>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).study.clone()
    }

    fn verify_study_key(&self, supplied: Option<&str>) -> bool {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match (supplied, guard.study.as_ref()) {
            (Some(key), Some(share)) if guard.running => {
                constant_time_eq(key.trim().as_bytes(), share.key.as_bytes())
            }
            _ => false,
        }
    }

    fn emit_study_status_if_active(&self) {
        let status = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running || guard.study.is_none() {
                return;
            }
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    pub fn record_study_pulse(&self, input: StudyPulseInput) -> Result<(), ApiError> {
        let (slide_index, signal, concepts) =
            StudyPulseState::parse_input(input).map_err(ApiError::bad_request)?;
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.running || guard.study.is_none() {
                return Err(ApiError::not_found("Nothing is being shared."));
            }
            guard.study_pulse.record(slide_index, signal, concepts);
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        Ok(())
    }

    /// Sends Teacher Sight's latest note down to the casting device; `None` takes it away.
    pub fn publish_coach_cue(&self, cue: Option<CoachCue>) {
        self.coach_cue_tx.send_if_modified(|current| {
            let changed = *current != cue;
            *current = cue;
            changed
        });
    }

    /// Validates and broadcasts a remote presenter clicker command (`next | prev | overview | notes`)
    /// via `AppEvent::DeckCommand` so the open `<didactum-deck>` advances live.
    pub fn dispatch_deck_command(&self, action: &str) -> Result<DeckCommandEvent, ApiError> {
        let normalized = action.trim().to_ascii_lowercase();
        if !matches!(normalized.as_str(), "next" | "prev" | "overview" | "notes") {
            return Err(ApiError::bad_request(format!(
                "invalid deck remote action '{action}'; expected next, prev, overview, or notes"
            )));
        }
        let ev = DeckCommandEvent { action: normalized };
        let _ = self.event_tx.send(AppEvent::DeckCommand(ev.clone()));
        Ok(ev)
    }

    /// Returns all currently persisted trusted paired devices.
    pub fn trusted_devices(&self) -> Vec<TrustedCastDevice> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .trusted_devices
            .clone()
    }

    /// Returns the path of the persisted `cast_trusted_devices.json` registry.
    pub fn trusted_devices_path(&self) -> PathBuf {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .trusted_devices_path
            .clone()
    }

    /// Sets the explicit AirPlay LAN trust policy and updates discovery and sidecar if running.
    pub async fn set_airplay_policy(&self, policy: AirPlayTrustPolicy) -> CastStatus {
        let restart_info = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.airplay_policy = policy;
            guard
                .running
                .then(|| {
                    guard.lan_ip.clone().map(|ip| {
                        (
                            ip,
                            guard.display_name.clone(),
                            guard.mac_address.clone(),
                            guard.airplay_bridge_bin_override.clone(),
                        )
                    })
                })
                .flatten()
        };
        if let Some((ip, display_name, mac_address, bin_override)) = restart_info {
            if let Some((airplay_ready, dial_ready)) = self
                .restart_discovery_and_airplay(
                    &ip,
                    policy,
                    &display_name,
                    &mac_address,
                    bin_override.as_deref(),
                    true,
                )
                .await
            {
                let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                guard.airplay_ready = airplay_ready;
                guard.dial_ready = dial_ready;
            }
        }
        let status = self.status();
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        status
    }

    /// Pairs a device after PIN verification, mints a 256-bit trust token, and persists its
    /// SHA-256 hash to `<data_dir>/cast_trusted_devices.json` so returning devices reconnect
    /// automatically with zero PIN re-entry.
    pub fn pair_trusted_device(&self, device_name: &str) -> Result<(TrustedCastDevice, String), ApiError> {
        let clean_name = sanitize_device_name(device_name);
        let raw_token = {
            let mut rng = rand::thread_rng();
            let bytes: [u8; 32] = rng.gen();
            hex::encode(bytes)
        };
        let token_hash = hash_trust_token(&raw_token);
        let now = now_secs();
        let record = TrustedCastDevice {
            id: uuid::Uuid::new_v4().to_string(),
            device_name: clean_name,
            token_hash,
            paired_at: now,
            last_seen_at: now,
        };
        let (path, snapshot_list, status) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.trusted_devices.push(record.clone());
            if guard.trusted_devices.len() > MAX_TRUSTED_DEVICES {
                guard
                    .trusted_devices
                    .sort_by_key(|d| std::cmp::Reverse(d.last_seen_at));
                guard.trusted_devices.truncate(MAX_TRUSTED_DEVICES);
            }
            (
                guard.trusted_devices_path.clone(),
                guard.trusted_devices.clone(),
                guard.status(),
            )
        };
        persist_trusted_devices(&path, &snapshot_list)?;
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        Ok((record, raw_token))
    }

    /// Revokes every paired device, deletes `cast_trusted_devices.json`, and emits `CastStatus`.
    pub fn reset_trusted_devices(&self) -> Result<CastStatus, ApiError> {
        let (path, status) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.trusted_devices.clear();
            guard.connected_device = None;
            (guard.trusted_devices_path.clone(), guard.status())
        };
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(ApiError::internal(format!(
                    "failed to remove trusted cast devices file {}: {err}",
                    path.display()
                )));
            }
        }
        let _ = self.event_tx.send(AppEvent::CastStatus(status.clone()));
        Ok(status)
    }

    fn verify_trust_token_locked(&self, supplied: &str) -> Option<TrustedCastDevice> {
        let clean = supplied.trim();
        if clean.is_empty() {
            return None;
        }
        let candidate_hash = hash_trust_token(clean);
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.running {
            return None;
        }
        let now = now_secs();
        let mut matched: Option<TrustedCastDevice> = None;
        for device in &mut guard.trusted_devices {
            if constant_time_eq(candidate_hash.as_bytes(), device.token_hash.as_bytes()) {
                device.last_seen_at = now;
                matched = Some(device.clone());
                break;
            }
        }
        matched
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
        if let Some(supplied) = token {
            let clean = supplied.trim();
            if !clean.is_empty() {
                let candidate_hash = hash_trust_token(clean);
                if guard
                    .trusted_devices
                    .iter()
                    .any(|d| constant_time_eq(candidate_hash.as_bytes(), d.token_hash.as_bytes()))
                {
                    return true;
                }
            }
        }
        false
    }

    /// Changes each time a casting device disconnects while the receiver stays up.
    pub fn subscribe_sender_gone(&self) -> watch::Receiver<u64> {
        self.sender_gone_tx.subscribe()
    }

    /// Resets live sender state cleanly when a casting device disconnects (AirPlay Bye/EOF,
    /// browser Stop Casting, WebRTC DataChannel stop, or DIAL DELETE), clearing the active frame
    /// buffer and emitting an updated `CastStatus` so the receiver UI returns to Ready immediately.
    pub fn handle_sender_disconnected(&self) {
        self.publish_coach_cue(None);
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.connected_device = None;
            guard.last_frame = None;
            guard.frame_seq = 0; // clear live sequence on sender disconnect
            guard.reset_settle_state();
            guard.status()
        };
        self.live_frame_tx.send_replace(None);
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
        self.sender_gone_tx.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn mark_disconnected(&self) {
        self.handle_sender_disconnected();
    }

    fn mark_connected(&self, device_name: String) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.connected_device = Some(device_name);
            guard.status()
        };
        let _ = self.event_tx.send(AppEvent::CastStatus(status));
    }

    /// Ingests a hardware-decoded JPEG frame (e.g. from `VideoToolbox` via WebRTC or the local
    /// AirPlay bridge) straight into the `<0.5ms` dHash + MJPEG + Teacher Sight pipeline.
    pub fn ingest_decoded_frame(
        &self,
        device_name: &str,
        jpeg_bytes: Vec<u8>,
        width: Option<u32>,
        height: Option<u32>,
    ) {
        if let Err(err) = self.ingest_frame_inner(
            device_name,
            Some("image/jpeg"),
            jpeg_bytes,
            width.filter(|&w| w > 0),
            height.filter(|&h| h > 0),
        ) {
            tracing::debug!(error = %err, "dropped decoded cast frame");
        }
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
        self.ingest_frame_inner(device_name, content_type, bytes, None, None)
    }

    /// Async counterpart to [`Self::ingest_frame`] that runs image normalization, signature
    /// computation, and snapshot disk I/O on `tokio::task::spawn_blocking` outside `CastInner`.
    pub async fn ingest_frame_async(
        &self,
        device_name: &str,
        content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<CastFrameEvent, ApiError> {
        let device = device_name.to_string();
        let ct = content_type.map(str::to_string);
        let prepared = tokio::task::spawn_blocking(move || {
            prepare_frame_blocking(&device, ct.as_deref(), bytes, None, None)
        })
        .await
        .map_err(|e| ApiError::internal(format!("cast frame decode task failed: {e}")))??;

        let plan = self.plan_ingest_frame_locked(prepared);
        self.live_frame_tx.send_replace(Some(plan.frame));

        let Some(pending) = plan.pending_write else {
            return Ok(self.finish_ingest_events(
                plan.device_name,
                plan.width,
                plan.height,
                plan.frame_seq,
                plan.now_unix,
                plan.captured_count,
                false,
                plan.settled_now,
                plan.device_changed.then(|| self.status()),
            ));
        };

        let write_result = tokio::task::spawn_blocking(move || {
            let res = write_snapshot_file(&pending);
            (pending, res)
        })
        .await;

        let (pending, res) = match write_result {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "cast snapshot write task failed");
                return Ok(self.finish_ingest_events(
                    plan.device_name,
                    plan.width,
                    plan.height,
                    plan.frame_seq,
                    plan.now_unix,
                    plan.captured_count,
                    false,
                    None,
                    plan.device_changed.then(|| self.status()),
                ));
            }
        };

        let outcome = self.commit_ingest_snapshot_locked(
            pending,
            res,
            plan.immediate_settle_scores,
            plan.device_changed,
        );
        if !outcome.paths_to_remove.is_empty() {
            let paths = outcome.paths_to_remove;
            let _ = tokio::task::spawn_blocking(move || remove_snapshot_files(paths)).await;
        }

        Ok(self.finish_ingest_events(
            plan.device_name,
            plan.width,
            plan.height,
            plan.frame_seq,
            plan.now_unix,
            outcome.captured_count,
            outcome.captured_new_snapshot,
            outcome.settled_now,
            outcome.status_update,
        ))
    }

    fn ingest_frame_inner(
        &self,
        device_name: &str,
        content_type: Option<&str>,
        bytes: Vec<u8>,
        width_override: Option<u32>,
        height_override: Option<u32>,
    ) -> Result<CastFrameEvent, ApiError> {
        let prepared =
            prepare_frame_blocking(device_name, content_type, bytes, width_override, height_override)?;
        let plan = self.plan_ingest_frame_locked(prepared);
        self.live_frame_tx.send_replace(Some(plan.frame));

        let Some(pending) = plan.pending_write else {
            return Ok(self.finish_ingest_events(
                plan.device_name,
                plan.width,
                plan.height,
                plan.frame_seq,
                plan.now_unix,
                plan.captured_count,
                false,
                plan.settled_now,
                plan.device_changed.then(|| self.status()),
            ));
        };

        let res = write_snapshot_file(&pending);
        let outcome = self.commit_ingest_snapshot_locked(
            pending,
            res,
            plan.immediate_settle_scores,
            plan.device_changed,
        );
        remove_snapshot_files(outcome.paths_to_remove);

        Ok(self.finish_ingest_events(
            plan.device_name,
            plan.width,
            plan.height,
            plan.frame_seq,
            plan.now_unix,
            outcome.captured_count,
            outcome.captured_new_snapshot,
            outcome.settled_now,
            outcome.status_update,
        ))
    }

    fn plan_ingest_frame_locked(&self, prepared: PreparedFrame) -> IngestPlan {
        let now_unix = now_secs();
        let now_inst = Instant::now();
        let signature = prepared.signature;
        let width = prepared.width;
        let height = prepared.height;
        let clean_device = prepared.device_name;

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let prev_device = guard.connected_device.clone();
        guard.frame_seq = guard.frame_seq.saturating_add(1);
        let frame_seq = guard.frame_seq;
        guard.connected_device = Some(clean_device.clone());

        let frame = Arc::new(LiveFrame {
            bytes: prepared.bytes,
            mime_type: prepared.mime_type,
            device_name: clean_device.clone(),
            width,
            height,
            frame_seq,
            captured_at: now_unix,
            signature,
        });

        let (should_capture, change_score, tile_delta) =
            match (guard.last_capture_at, guard.last_capture_sig.as_ref()) {
                (None, _) => (true, 64, 255),
                (Some(last_at), Some(last_sig)) => {
                    let elapsed = now_inst.saturating_duration_since(last_at);
                    let (visually_changed, score, tile_delta) =
                        frames_visually_changed(last_sig, &signature);
                    let changed = visually_changed && elapsed >= guard.min_change_cooldown;
                    let periodic = elapsed >= guard.capture_interval;
                    (changed || periodic, score, tile_delta)
                }
                (Some(_), None) => (true, 64, 255),
            };

        guard.last_frame_snapshot = None;
        guard.last_frame = Some(Arc::clone(&frame));

        // Visual Settle Detector: debounce rapid motion/scrolling/drawing into crisp settled
        // keyframes delivered over `latest_settled_tx` (single-flight latest-frame-wins).
        let mut schedule_timer: Option<(u64, Duration)> = None;
        let mut immediate_settle = false;

        if guard.pending_settle_seq.is_some() {
            let ref_sig = guard
                .pending_candidate_sig
                .as_ref()
                .or(guard.last_settled_sig.as_ref());
            let motion = ref_sig
                .map(|prev| frames_visually_changed(prev, &signature).0)
                .unwrap_or(true);
            if motion {
                guard.pending_settle_seq = Some(frame_seq);
                guard.pending_candidate_sig = Some(signature);
                guard.last_change_at = Some(now_inst);
                let max_wait_hit = guard
                    .first_pending_change_at
                    .is_some_and(|first| {
                        now_inst.saturating_duration_since(first) >= guard.max_settle_wait
                    });
                if max_wait_hit || guard.settle_delay.is_zero() {
                    immediate_settle = true;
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
                immediate_settle = true;
            }
        } else {
            let changed_from_settled = guard
                .last_settled_sig
                .as_ref()
                .map(|prev| frames_visually_changed(prev, &signature).0)
                .unwrap_or(true);
            if changed_from_settled {
                guard.pending_settle_seq = Some(frame_seq);
                guard.pending_candidate_sig = Some(signature);
                guard.first_pending_change_at = Some(now_inst);
                guard.last_change_at = Some(now_inst);
                if guard.settle_delay.is_zero() {
                    immediate_settle = true;
                } else {
                    guard.settle_generation = guard.settle_generation.wrapping_add(1);
                    if let Some(old) = guard.settle_timer.take() {
                        old.abort();
                    }
                    schedule_timer = Some((guard.settle_generation, guard.settle_delay));
                }
            }
        }

        let immediate_settle_scores = if immediate_settle {
            let (_, s_score, s_tile) = guard
                .last_settled_sig
                .as_ref()
                .map(|prev| frames_visually_changed(prev, &signature))
                .unwrap_or((true, 64, 255));
            Some((s_score, s_tile))
        } else {
            None
        };

        let pending_write = if should_capture {
            Some(prepare_snapshot_write_locked(
                &mut guard,
                &frame,
                change_score,
                tile_delta,
                now_inst,
            ))
        } else if let Some((s_score, s_tile)) = immediate_settle_scores {
            Some(prepare_snapshot_write_locked(
                &mut guard,
                &frame,
                s_score,
                s_tile,
                now_inst,
            ))
        } else {
            None
        };

        if let Some((expected_gen, delay)) = schedule_timer {
            let rt_opt = tokio::runtime::Handle::try_current().ok().or_else(|| {
                self.tokio_handle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
            if let Some(rt) = rt_opt {
                let inner_arc = Arc::clone(&self.inner);
                let settled_tx = self.latest_settled_tx.clone();
                let ev_tx = self.event_tx.clone();
                let handle = rt.spawn(run_settle_timer(
                    inner_arc,
                    settled_tx,
                    ev_tx,
                    expected_gen,
                    delay,
                ));
                guard.settle_timer = Some(handle);
            }
        }

        let captured_count = guard.snapshots.len();
        let device_changed = prev_device.as_deref() != Some(clean_device.as_str());

        IngestPlan {
            frame,
            device_name: clean_device,
            width,
            height,
            frame_seq,
            now_unix,
            captured_count,
            device_changed,
            settled_now: None,
            immediate_settle_scores,
            pending_write,
        }
    }

    fn commit_ingest_snapshot_locked(
        &self,
        pending: PendingSnapshotWrite,
        write_res: Result<(), ApiError>,
        immediate_settle_scores: Option<(u32, u8)>,
        device_changed: bool,
    ) -> IngestCommitOutcome {
        if let Err(err) = write_res {
            tracing::warn!(error = %err, "failed to persist cast keyframe snapshot");
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            return IngestCommitOutcome {
                captured_count: guard.snapshots.len(),
                captured_new_snapshot: false,
                settled_now: None,
                status_update: device_changed.then(|| guard.status()),
                paths_to_remove: Vec::new(),
            };
        }

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let stale_path = pending.full_path.clone();
        let Ok(paths_to_remove) = commit_snapshot_write_locked(&mut guard, &pending, true) else {
            return IngestCommitOutcome {
                captured_count: guard.snapshots.len(),
                captured_new_snapshot: false,
                settled_now: None,
                status_update: device_changed.then(|| guard.status()),
                paths_to_remove: vec![stale_path],
            };
        };

        let mut settled_now = None;
        if let Some((settled_score, settled_tile_delta)) = immediate_settle_scores {
            let is_current_pending = guard.pending_settle_seq == Some(pending.frame_seq)
                || guard.frame_seq == pending.frame_seq;
            if is_current_pending {
                let mut snap = pending.snap.clone();
                snap.change_score = settled_score;
                snap.tile_max_delta = settled_tile_delta;
                guard.last_settled_sig = Some(pending.signature);
                guard.pending_settle_seq = None;
                guard.pending_candidate_sig = None;
                guard.first_pending_change_at = None;
                guard.last_change_at = None;
                guard.settle_generation = guard.settle_generation.wrapping_add(1);
                if let Some(old) = guard.settle_timer.take() {
                    old.abort();
                }
                settled_now = Some(snap);
            }
        }

        let captured_count = guard.snapshots.len();
        let status_update = Some(guard.status());
        IngestCommitOutcome {
            captured_count,
            captured_new_snapshot: true,
            settled_now,
            status_update,
            paths_to_remove,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_ingest_events(
        &self,
        device_name: String,
        width: Option<u32>,
        height: Option<u32>,
        frame_seq: u64,
        captured_at: i64,
        captured_count: usize,
        captured_new_snapshot: bool,
        settled_now: Option<CastSnapshot>,
        status_update: Option<CastStatus>,
    ) -> CastFrameEvent {
        let ev = CastFrameEvent {
            device_name,
            width,
            height,
            frame_seq,
            captured_count,
            captured_new_snapshot,
            captured_at,
        };
        if let Some(settled) = settled_now {
            self.latest_settled_tx.send_replace(Some(settled));
        }
        let _ = self.event_tx.send(AppEvent::CastFrame(ev.clone()));
        if let Some(st) = status_update {
            let _ = self.event_tx.send(AppEvent::CastStatus(st));
        }
        ev
    }
}

struct PreparedFrame {
    bytes: Arc<Vec<u8>>,
    mime_type: String,
    device_name: String,
    width: Option<u32>,
    height: Option<u32>,
    signature: FrameSignature,
}

struct PendingSnapshotWrite {
    snapshots_dir: PathBuf,
    full_path: PathBuf,
    snap: CastSnapshot,
    bytes: Arc<Vec<u8>>,
    signature: FrameSignature,
    frame_seq: u64,
    now_inst: Instant,
    expected_gen: u64,
}

struct IngestPlan {
    frame: Arc<LiveFrame>,
    device_name: String,
    width: Option<u32>,
    height: Option<u32>,
    frame_seq: u64,
    now_unix: i64,
    captured_count: usize,
    device_changed: bool,
    settled_now: Option<CastSnapshot>,
    immediate_settle_scores: Option<(u32, u8)>,
    pending_write: Option<PendingSnapshotWrite>,
}

struct IngestCommitOutcome {
    captured_count: usize,
    captured_new_snapshot: bool,
    settled_now: Option<CastSnapshot>,
    status_update: Option<CastStatus>,
    paths_to_remove: Vec<PathBuf>,
}

fn prepare_frame_blocking(
    device_name: &str,
    content_type: Option<&str>,
    mut bytes: Vec<u8>,
    width_override: Option<u32>,
    height_override: Option<u32>,
) -> Result<PreparedFrame, ApiError> {
    if bytes.is_empty() {
        return Err(ApiError::bad_request("empty frame payload"));
    }
    if bytes.len() > MAX_CAST_BODY_BYTES {
        return Err(ApiError::new(
            protocol::ErrorCode::PayloadTooLarge,
            "frame exceeds 4 MB cap",
        ));
    }
    let unsupported = || ApiError::bad_request("unsupported image payload");
    let mut mime_type = frame_mime(&bytes, content_type).ok_or_else(unsupported)?;
    // The live view, dimensions and snapshots take JPEG, PNG and WebP; the rest become JPEG.
    if !matches!(mime_type, "image/jpeg" | "image/png" | "image/webp") {
        bytes = tutor::normalize_image_to_jpeg(&bytes, CAST_FRAME_MAX_DIM)
            .map_err(|_| unsupported())?;
        mime_type = protocol::constants::files::sniff_image_mime(&bytes).unwrap_or(mime_type);
    }
    let (parsed_w, parsed_h) = parse_image_dimensions(&bytes);
    let width = width_override.or(parsed_w);
    let height = height_override.or(parsed_h);
    let signature = compute_frame_signature(&bytes);
    let clean_device = sanitize_device_name(device_name);
    Ok(PreparedFrame {
        bytes: Arc::new(bytes),
        mime_type: mime_type.to_string(),
        device_name: clean_device,
        width,
        height,
        signature,
    })
}

fn build_live_frame_snapshot(frame: &LiveFrame) -> CastSnapshot {
    CastSnapshot {
        id: format!("live-{}", frame.frame_seq),
        seq: frame.frame_seq,
        captured_at: frame.captured_at,
        device_name: frame.device_name.clone(),
        mime_type: frame.mime_type.clone(),
        size_bytes: frame.bytes.len(),
        change_score: 64,
        tile_max_delta: 255,
        path: String::new(),
        width: frame.width,
        height: frame.height,
        dhash: frame.signature.dhash,
        ocr_text: None,
    }
}

fn read_snapshot_file(snap: CastSnapshot) -> Result<(CastSnapshot, Vec<u8>), ApiError> {
    let bytes = std::fs::read(&snap.path)
        .map_err(|e| ApiError::not_found(format!("cast snapshot file missing on disk: {e}")))?;
    Ok((snap, bytes))
}

fn prepare_snapshot_write_locked(
    guard: &mut CastInner,
    frame: &LiveFrame,
    change_score: u32,
    tile_max_delta: u8,
    now_inst: Instant,
) -> PendingSnapshotWrite {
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
    let snap = CastSnapshot {
        id,
        seq,
        captured_at: frame.captured_at,
        device_name: frame.device_name.clone(),
        mime_type: frame.mime_type.clone(),
        size_bytes: frame.bytes.len(),
        change_score,
        tile_max_delta,
        path: full_path.display().to_string(),
        width: frame.width,
        height: frame.height,
        dhash: frame.signature.dhash,
        ocr_text: None,
    };
    PendingSnapshotWrite {
        snapshots_dir: guard.snapshots_dir.clone(),
        full_path,
        snap,
        bytes: Arc::clone(&frame.bytes),
        signature: frame.signature,
        frame_seq: frame.frame_seq,
        now_inst,
        expected_gen: guard.snapshots_generation,
    }
}

fn write_snapshot_file(pending: &PendingSnapshotWrite) -> Result<(), ApiError> {
    std::fs::create_dir_all(&pending.snapshots_dir).map_err(|e| {
        ApiError::internal(format!(
            "failed to create cast snapshot directory {}: {e}",
            pending.snapshots_dir.display()
        ))
    })?;
    std::fs::write(&pending.full_path, pending.bytes.as_slice())
        .map_err(|e| ApiError::internal(format!("failed to write cast snapshot: {e}")))
}

fn commit_snapshot_write_locked(
    guard: &mut CastInner,
    pending: &PendingSnapshotWrite,
    update_capture_tracking: bool,
) -> Result<Vec<PathBuf>, ()> {
    if guard.snapshots_generation != pending.expected_gen {
        return Err(());
    }
    guard.snapshots.push_back(pending.snap.clone());
    let mut evicted_paths = Vec::new();
    while guard.snapshots.len() > MAX_CAST_SNAPSHOTS {
        if let Some(evicted) = guard.snapshots.pop_front() {
            evicted_paths.push(PathBuf::from(evicted.path));
        }
    }
    if update_capture_tracking {
        guard.last_capture_at = Some(pending.now_inst);
        guard.last_capture_sig = Some(pending.signature);
    }
    if guard
        .last_frame
        .as_ref()
        .is_some_and(|f| f.frame_seq == pending.frame_seq)
    {
        guard.last_frame_snapshot = Some((pending.frame_seq, pending.snap.clone()));
    }
    Ok(evicted_paths)
}

fn remove_snapshot_files(paths: Vec<PathBuf>) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn remove_cleared_snapshot_files(drained: Vec<PathBuf>, dir: &Path) {
    remove_snapshot_files(drained);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

async fn run_settle_timer(
    inner_arc: Arc<Mutex<CastInner>>,
    settled_tx: watch::Sender<Option<CastSnapshot>>,
    ev_tx: broadcast::Sender<AppEvent>,
    expected_gen: u64,
    delay: Duration,
) {
    tokio::time::sleep(delay).await;
    let prep = {
        let mut g = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
        if g.settle_generation != expected_gen || g.pending_settle_seq.is_none() {
            return;
        }
        g.settle_timer = None;
        let Some(frame) = g.last_frame.clone() else {
            return;
        };
        let (_, settled_change_score, settled_tile_delta) = g
            .last_settled_sig
            .as_ref()
            .map(|prev| frames_visually_changed(prev, &frame.signature))
            .unwrap_or((true, 64, 255));
        if let Some((seq, existing)) = g.last_frame_snapshot.as_ref() {
            if *seq == frame.frame_seq {
                let mut snap = existing.clone();
                snap.change_score = settled_change_score;
                snap.tile_max_delta = settled_tile_delta;
                g.last_settled_sig = Some(frame.signature);
                g.pending_settle_seq = None;
                g.pending_candidate_sig = None;
                g.first_pending_change_at = None;
                g.last_change_at = None;
                g.settle_generation = g.settle_generation.wrapping_add(1);
                settled_tx.send_replace(Some(snap));
                return;
            }
        }
        let pending = prepare_snapshot_write_locked(
            &mut g,
            &frame,
            settled_change_score,
            settled_tile_delta,
            Instant::now(),
        );
        (pending, settled_change_score, settled_tile_delta)
    };

    let (pending, settled_change_score, settled_tile_delta) = prep;
    let write_res = tokio::task::spawn_blocking(move || {
        let res = write_snapshot_file(&pending);
        (pending, res)
    })
    .await;

    let Ok((pending, res)) = write_res else {
        return;
    };
    if let Err(err) = res {
        tracing::warn!(error = %err, "failed to persist settled cast keyframe");
        return;
    }

    let stale_path = pending.full_path.clone();
    let (promoted, paths_to_remove) = {
        let mut g = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
        if g.settle_generation != expected_gen || g.pending_settle_seq.is_none() {
            (None, vec![stale_path])
        } else {
            match commit_snapshot_write_locked(&mut g, &pending, true) {
                Ok(evicted) => {
                    let mut snap = pending.snap.clone();
                    snap.change_score = settled_change_score;
                    snap.tile_max_delta = settled_tile_delta;
                    g.last_settled_sig = Some(pending.signature);
                    g.pending_settle_seq = None;
                    g.pending_candidate_sig = None;
                    g.first_pending_change_at = None;
                    g.last_change_at = None;
                    g.settle_generation = g.settle_generation.wrapping_add(1);
                    (Some((snap, g.status())), evicted)
                }
                Err(()) => (None, vec![stale_path]),
            }
        }
    };

    if !paths_to_remove.is_empty() {
        let _ = tokio::task::spawn_blocking(move || remove_snapshot_files(paths_to_remove)).await;
    }
    if let Some((snap, status)) = promoted {
        settled_tx.send_replace(Some(snap));
        let _ = ev_tx.send(AppEvent::CastStatus(status));
    }
}

/// Deletes snapshot files in `dir` that no ring entry points at (left by a crash or a past session).
fn sweep_orphan_snapshots(dir: &Path, keep: &[PathBuf]) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && !keep.contains(p))
        .filter(|p| std::fs::remove_file(p).is_ok())
        .count()
}

/* ---------------- TLS Identity Minting & Persisted Port ---------------- */

#[cfg(target_os = "macos")]
const OPENSSL_BIN: &str = "/usr/bin/openssl";
#[cfg(not(target_os = "macos"))]
const OPENSSL_BIN: &str = "openssl";

fn ensure_tls_identity(tls_dir: &Path, lan_ip: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let parsed_ip: IpAddr = lan_ip
        .trim()
        .parse()
        .map_err(|e| format!("invalid LAN IP '{lan_ip}' for TLS SAN: {e}"))?;
    let ip_str = parsed_ip.to_string();

    let cert_path = tls_dir.join("cert.der");
    let key_path = tls_dir.join("key.der");
    let san_path = tls_dir.join("san_ip.txt");

    if let (Ok(saved_ip), Ok(cert_der), Ok(key_der)) = (
        std::fs::read_to_string(&san_path),
        std::fs::read(&cert_path),
        std::fs::read(&key_path),
    ) {
        let fresh = std::fs::metadata(&cert_path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
            .is_some_and(|age| age < TLS_CERT_RENEW_AFTER);
        if fresh
            && saved_ip.trim() == ip_str
            && !cert_der.is_empty()
            && !key_der.is_empty()
            && build_tls_acceptor(&cert_der, &key_der).is_ok()
        {
            return Ok((cert_der, key_der));
        }
    }

    first_usable_identity(|| mint_tls_identity(tls_dir, &ip_str))
}

/// LibreSSL drops a leading zero byte from about one EC key in 256 and rustls rejects the
/// result, so mint again until the pair loads.
fn first_usable_identity(
    mut mint: impl FnMut() -> Result<(Vec<u8>, Vec<u8>), String>,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut rejected = String::new();
    for _ in 0..4 {
        let (cert_der, key_der) = mint()?;
        match build_tls_acceptor(&cert_der, &key_der) {
            Ok(_) => return Ok((cert_der, key_der)),
            Err(err) => rejected = err,
        }
    }
    Err(rejected)
}

fn mint_tls_identity(tls_dir: &Path, ip_str: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let cert_path = tls_dir.join("cert.der");
    let key_path = tls_dir.join("key.der");
    let san_path = tls_dir.join("san_ip.txt");

    std::fs::create_dir_all(tls_dir)
        .map_err(|e| format!("failed to create cast_tls dir {}: {e}", tls_dir.display()))?;

    let nonce = uuid::Uuid::new_v4().to_string();
    let cfg_path = tls_dir.join(format!("openssl-{nonce}.cnf"));
    let ec_tmp = tls_dir.join(format!("ec-{nonce}.tmp"));
    let key_tmp = tls_dir.join(format!("key-{nonce}.der.tmp"));
    let cert_tmp = tls_dir.join(format!("cert-{nonce}.der.tmp"));
    let rnd_tmp = tls_dir.join(format!("rnd-{nonce}.tmp"));

    let cfg_body = format!(
        "[req]\n\
         distinguished_name = dn\n\
         x509_extensions = v3_req\n\
         prompt = no\n\
         \n\
         [dn]\n\
         CN = Didactum Cast\n\
         \n\
         [v3_req]\n\
         basicConstraints = critical, CA:FALSE\n\
         keyUsage = critical, digitalSignature, keyEncipherment\n\
         extendedKeyUsage = serverAuth\n\
         subjectAltName = IP:{ip_str},DNS:localhost\n"
    );

    let cleanup = || {
        let _ = std::fs::remove_file(&cfg_path);
        let _ = std::fs::remove_file(&ec_tmp);
        let _ = std::fs::remove_file(&key_tmp);
        let _ = std::fs::remove_file(&cert_tmp);
        let _ = std::fs::remove_file(&rnd_tmp);
    };

    if let Err(e) = std::fs::write(&cfg_path, cfg_body) {
        cleanup();
        return Err(format!("failed to write openssl config: {e}"));
    }

    let run_openssl = |args: &[&str]| -> Result<(), String> {
        let output = std::process::Command::new(OPENSSL_BIN)
            .args(args)
            .env("RANDFILE", &rnd_tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("failed to execute {OPENSSL_BIN}: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "{OPENSSL_BIN} failed ({}): {}",
                output.status,
                stderr.trim()
            ));
        }
        Ok(())
    };

    let cfg_s = cfg_path.to_string_lossy().into_owned();
    let ec_s = ec_tmp.to_string_lossy().into_owned();
    let key_s = key_tmp.to_string_lossy().into_owned();
    let cert_s = cert_tmp.to_string_lossy().into_owned();

    if let Err(e) = run_openssl(&[
        "ecparam",
        "-name",
        "prime256v1",
        "-genkey",
        "-noout",
        "-out",
        &ec_s,
    ]) {
        cleanup();
        return Err(e);
    }

    if let Err(e) = run_openssl(&[
        "pkcs8",
        "-topk8",
        "-nocrypt",
        "-in",
        &ec_s,
        "-outform",
        "DER",
        "-out",
        &key_s,
    ]) {
        cleanup();
        return Err(e);
    }

    if let Err(e) = run_openssl(&[
        "req",
        "-new",
        "-x509",
        "-key",
        &ec_s,
        "-sha256",
        "-days",
        TLS_CERT_VALIDITY_DAYS,
        "-config",
        &cfg_s,
        "-extensions",
        "v3_req",
        "-outform",
        "DER",
        "-out",
        &cert_s,
    ]) {
        cleanup();
        return Err(e);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&key_tmp, std::fs::Permissions::from_mode(0o600));
    }

    let cert_der = match std::fs::read(&cert_tmp) {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            cleanup();
            return Err("minted TLS certificate is empty".to_string());
        }
        Err(e) => {
            cleanup();
            return Err(format!("failed to read minted TLS cert: {e}"));
        }
    };
    let key_der = match std::fs::read(&key_tmp) {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            cleanup();
            return Err("minted TLS private key is empty".to_string());
        }
        Err(e) => {
            cleanup();
            return Err(format!("failed to read minted TLS key: {e}"));
        }
    };

    if let Err(e) = std::fs::rename(&key_tmp, &key_path) {
        cleanup();
        return Err(format!("failed to persist TLS key: {e}"));
    }
    if let Err(e) = std::fs::rename(&cert_tmp, &cert_path) {
        cleanup();
        return Err(format!("failed to persist TLS cert: {e}"));
    }
    let _ = std::fs::write(&san_path, format!("{ip_str}\n"));
    let _ = std::fs::remove_file(&cfg_path);
    let _ = std::fs::remove_file(&ec_tmp);
    let _ = std::fs::remove_file(&rnd_tmp);

    Ok((cert_der, key_der))
}

fn build_tls_acceptor(cert_der: &[u8], key_der: &[u8]) -> Result<TlsAcceptor, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls protocol versions error: {e}"))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert_der.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec())),
        )
        .map_err(|e| format!("rustls cert/key config error: {e}"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn bind_lan_listener(port: Option<u16>, tls_dir: &Path) -> Result<TcpListener, ApiError> {
    let env_bind = std::env::var(ENV_CAST_BIND).ok();
    bind_lan_listener_with_env(port, env_bind.as_deref(), tls_dir).await
}

/// Binds a dual-stack IPv6 (`[::]:port`, `IPV6_V6ONLY = false`) TCP listener so both IPv4
/// and IPv6 (`fe80::` / `fd00::`) mDNS clients connect on the first SYN,
/// falling back cleanly to IPv4-only (`0.0.0.0:port`) on hosts without IPv6.
async fn bind_dual_stack_or_v4(port: u16) -> std::io::Result<TcpListener> {
    let try_dual = || -> std::io::Result<TcpListener> {
        let sock = socket2::Socket::new(
            socket2::Domain::IPV6,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?;
        sock.set_only_v6(false)?;
        sock.set_reuse_address(true)?;
        sock.set_nonblocking(true)?;
        let addr = SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port));
        sock.bind(&addr.into())?;
        sock.listen(128)?;
        let std_listener: std::net::TcpListener = sock.into();
        TcpListener::from_std(std_listener)
    };
    match try_dual() {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await,
    }
}

async fn bind_lan_listener_with_env(
    port: Option<u16>,
    bind_env: Option<&str>,
    tls_dir: &Path,
) -> Result<TcpListener, ApiError> {
    if let Some(explicit_port) = port {
        return bind_dual_stack_or_v4(explicit_port).await.map_err(|e| {
            ApiError::unavailable(format!(
                "Could not start the Cast receiver on port {explicit_port}: {e}"
            ))
        });
    }
    if let Some(raw) = bind_env {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let addr = trimmed.parse::<SocketAddr>().map_err(|e| {
                ApiError::bad_request(format!("invalid {ENV_CAST_BIND} '{trimmed}': {e}"))
            })?;
            return TcpListener::bind(addr).await.map_err(|e| {
                ApiError::unavailable(format!("Could not start the Cast receiver on {addr}: {e}"))
            });
        }
    }

    // Try fixed default port 7788 first so Chromebook bookmarks & TLS trust stay stable across restarts.
    let port_file = tls_dir.join("port.txt");
    if let Ok(listener) = bind_dual_stack_or_v4(DEFAULT_CAST_PORT).await {
        let _ = std::fs::create_dir_all(tls_dir);
        let _ = std::fs::write(&port_file, format!("{DEFAULT_CAST_PORT}\n"));
        return Ok(listener);
    }

    // Port 7788 is already in use: fall back cleanly to an ephemeral port.
    let listener = bind_dual_stack_or_v4(0).await.map_err(|e| {
        ApiError::unavailable(format!("Could not start the Cast receiver: {e}"))
    })?;
    if let Ok(local) = listener.local_addr() {
        let _ = std::fs::create_dir_all(tls_dir);
        let _ = std::fs::write(&port_file, format!("{}\n", local.port()));
    }
    Ok(listener)
}

/* ---------------- Zero-Copy Body & HTTP/TLS-Peek Server (hyper HTTP/1.1) ---------------- */

struct ArcBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for ArcBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

enum CastBody {
    Full(Full<Bytes>),
    Stream(mpsc::Receiver<Bytes>),
}

impl CastBody {
    fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        Self::Full(Full::new(bytes.into()))
    }
}

impl Body for CastBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.as_mut().get_mut() {
            CastBody::Full(full) => Pin::new(full).poll_frame(cx),
            CastBody::Stream(rx) => match rx.poll_recv(cx) {
                Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            CastBody::Full(full) => full.is_end_stream(),
            CastBody::Stream(_) => false,
        }
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        match self {
            CastBody::Full(full) => full.size_hint(),
            CastBody::Stream(_) => hyper::body::SizeHint::default(),
        }
    }
}

fn lan_response(
    status: StatusCode,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> Response<CastBody> {
    let mut builder = Response::builder()
        .status(status)
        .header("content-type", content_type)
        .header("access-control-allow-origin", "*")
        .header(
            "access-control-allow-headers",
            "Content-Type, X-Cast-Pin, X-Cast-Token, X-Cast-Device",
        )
        .header(
            "access-control-allow-methods",
            "GET, POST, PUT, DELETE, OPTIONS",
        );
    for (k, v) in extra_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(name, val);
        }
    }
    builder
        .body(CastBody::from_bytes(body))
        .unwrap_or_else(|_| Response::new(CastBody::from_bytes(Bytes::new())))
}

fn header_str<'a>(req: &'a Request<Incoming>, name: &str) -> Option<&'a str> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

async fn collect_limited_body(body: Incoming) -> Result<Vec<u8>, StatusCode> {
    match timeout(
        HTTP_READ_TIMEOUT,
        Limited::new(body, MAX_CAST_BODY_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(collected)) => Ok(collected.to_bytes().to_vec()),
        Ok(Err(err)) => {
            if err.downcast_ref::<http_body_util::LengthLimitError>().is_some() {
                Err(StatusCode::PAYLOAD_TOO_LARGE)
            } else {
                Err(StatusCode::BAD_REQUEST)
            }
        }
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

async fn run_http_server(
    listener: TcpListener,
    receiver: Arc<CastReceiver>,
    shutdown_rx: watch::Receiver<bool>,
    sse_stop_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    active_sse_clients: Arc<AtomicUsize>,
) {
    run_http_server_with_limit(
        listener,
        receiver,
        shutdown_rx,
        sse_stop_rx,
        active_tasks,
        active_sse_clients,
        MAX_CONNECTIONS,
    )
    .await;
}

async fn run_http_server_with_limit(
    listener: TcpListener,
    receiver: Arc<CastReceiver>,
    mut shutdown_rx: watch::Receiver<bool>,
    sse_stop_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    active_sse_clients: Arc<AtomicUsize>,
    max_connections: usize,
) {
    let http_permits = Arc::new(Semaphore::new(max_connections));
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        let Ok(permit) = http_permits.clone().try_acquire_owned() else {
                            tracing::warn!("cast HTTP server is at its connection limit");
                            continue;
                        };
                        let rx = Arc::clone(&receiver);
                        let conn_shutdown = shutdown_rx.clone();
                        let conn_sse_stop = sse_stop_rx.clone();
                        let conn_tasks = Arc::clone(&active_tasks);
                        let conn_sse_clients = Arc::clone(&active_sse_clients);
                        active_tasks.spawn(async move {
                            let _permit = permit;
                            serve_lan_connection(
                                stream,
                                peer.ip(),
                                rx,
                                conn_shutdown,
                                conn_sse_stop,
                                conn_tasks,
                                conn_sse_clients,
                            )
                            .await;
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

async fn serve_lan_connection(
    stream: TcpStream,
    peer_ip: IpAddr,
    receiver: Arc<CastReceiver>,
    mut shutdown_rx: watch::Receiver<bool>,
    sse_stop_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    active_sse_clients: Arc<AtomicUsize>,
) {
    let _ = stream.set_nodelay(true);

    // Byte-0 TLS-Peek Multiplexing: `0x16` is the TLS Handshake record (ClientHello);
    // everything else is served as plain HTTP/1.1 on the exact same port.
    let mut first = [0u8; 1];
    let peeked = tokio::select! {
        _ = shutdown_rx.changed() => return,
        res = timeout(PEEK_TIMEOUT, stream.peek(&mut first)) => match res {
            Ok(Ok(n)) => n,
            _ => return,
        },
    };
    if peeked == 0 || *shutdown_rx.borrow() {
        return;
    }

    let mut builder = http1::Builder::new();
    builder
        .keep_alive(true)
        .timer(TokioTimer::new())
        .header_read_timeout(HTTP_READ_TIMEOUT);

    if first[0] == 0x16 {
        let acceptor = {
            receiver
                .tls_acceptor
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        let Some(acceptor) = acceptor else {
            return;
        };
        let tls_stream = tokio::select! {
            _ = shutdown_rx.changed() => return,
            res = timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => match res {
                Ok(Ok(s)) => s,
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "cast TLS handshake failed");
                    return;
                }
                Err(_) => {
                    tracing::debug!("cast TLS handshake timed out");
                    return;
                }
            },
        };
        let service_shutdown = shutdown_rx.clone();
        let service = service_fn(move |req| {
            let rx = Arc::clone(&receiver);
            let sd = service_shutdown.clone();
            let sse_sd = sse_stop_rx.clone();
            let tasks = Arc::clone(&active_tasks);
            let sse_clients = Arc::clone(&active_sse_clients);
            async move {
                Ok::<_, Infallible>(
                    handle_lan_request(req, peer_ip, rx, sd, sse_sd, tasks, sse_clients).await,
                )
            }
        });
        let conn = builder.serve_connection(TokioIo::new(tls_stream), service);
        tokio::select! {
            res = conn => {
                if let Err(err) = res {
                    tracing::debug!(error = %err, "cast HTTPS connection ended");
                }
            }
            _ = async {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
        }
    } else {
        let service_shutdown = shutdown_rx.clone();
        let service = service_fn(move |req| {
            let rx = Arc::clone(&receiver);
            let sd = service_shutdown.clone();
            let sse_sd = sse_stop_rx.clone();
            let tasks = Arc::clone(&active_tasks);
            let sse_clients = Arc::clone(&active_sse_clients);
            async move {
                Ok::<_, Infallible>(
                    handle_lan_request(req, peer_ip, rx, sd, sse_sd, tasks, sse_clients).await,
                )
            }
        });
        let conn = builder.serve_connection(TokioIo::new(stream), service);
        tokio::select! {
            res = conn => {
                if let Err(err) = res {
                    tracing::debug!(error = %err, "cast HTTP connection ended");
                }
            }
            _ = async {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
        }
    }
}

async fn handle_lan_request(
    req: Request<Incoming>,
    peer_ip: IpAddr,
    receiver: Arc<CastReceiver>,
    shutdown_rx: watch::Receiver<bool>,
    sse_stop_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    active_sse_clients: Arc<AtomicUsize>,
) -> Response<CastBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);

    if method == Method::OPTIONS {
        return lan_response(StatusCode::NO_CONTENT, "text/plain", &[], Bytes::new());
    }

    match (method, path.as_str()) {
        // ---- Protocol 1: Universal Zero-Install Web Cast ----
        (Method::GET, "/" | "/cast") => lan_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            &[("Cache-Control", "no-store")],
            receiver.cast_web_html(),
        ),
        (Method::GET, "/api/cast/info") => {
            let st = receiver.status();
            let body = json!({
                "name": st.display_name,
                "displayName": st.display_name,
                "requiresPin": true,
                "running": st.running,
                "httpsAvailable": st.https_url.is_some(),
                "connectedDevice": st.connected_device,
                "snapshotCount": st.snapshot_count,
                "deckOpen": receiver.deck_state().is_some(),
            })
            .to_string();
            lan_response(StatusCode::OK, "application/json", &[], body)
        }
        (Method::GET, "/study") => study_response(&req, query.as_deref(), &receiver),
        (Method::POST, "/api/cast/study/pulse") => {
            let param = |name: &str| query.as_deref().and_then(|q| query_param(q, name));
            let pin = header_str(&req, "x-cast-pin")
                .map(str::to_string)
                .or_else(|| param("pin"));
            let token = header_str(&req, "x-cast-token")
                .map(str::to_string)
                .or_else(|| param("token"));
            let by_key = receiver.verify_study_key(param("key").as_deref());
            if !by_key && !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing study key, cast PIN, or trust token"}"#.as_slice(),
                );
            }
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) if b.len() <= 16 * 1024 => b,
                Ok(_) => {
                    return lan_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "application/json",
                        &[],
                        br#"{"error":"pulse payload exceeds 16 KB limit"}"#.as_slice(),
                    );
                }
                Err(code) => {
                    return lan_response(
                        code,
                        "application/json",
                        &[],
                        br#"{"error":"failed to read pulse body"}"#.as_slice(),
                    );
                }
            };
            let input: StudyPulseInput = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(_) => {
                    return lan_response(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        &[],
                        br#"{"error":"invalid JSON pulse payload"}"#.as_slice(),
                    );
                }
            };
            match receiver.record_study_pulse(input) {
                Ok(()) => lan_response(
                    StatusCode::OK,
                    "application/json",
                    &[("Cache-Control", "no-store")],
                    br#"{"ok":true}"#.as_slice(),
                ),
                Err(err) => {
                    let status = if matches!(err.code, protocol::ErrorCode::NotFound) {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::BAD_REQUEST
                    };
                    let body = json!({ "error": err.message }).to_string();
                    lan_response(
                        status,
                        "application/json",
                        &[("Cache-Control", "no-store")],
                        body,
                    )
                }
            }
        }
        (Method::GET, "/api/cast/events") => {
            let query_param_of = |name: &str| query.as_deref().and_then(|q| query_param(q, name));
            // The share key only ever gets the follower's stream: slide numbers, never notes
            // or Teacher Sight. A PIN or token asking for `study=1` gets the same.
            let by_key = receiver.verify_study_key(query_param_of("key").as_deref());
            let follower = by_key || query_param_of("study").is_some();
            let query_pin = query.as_deref().and_then(|q| query_param(q, "pin"));
            let query_token = query.as_deref().and_then(|q| query_param(q, "token"));
            let pin = header_str(&req, "x-cast-pin")
                .map(str::to_string)
                .or(query_pin);
            let token = header_str(&req, "x-cast-token")
                .map(str::to_string)
                .or(query_token);
            if !by_key && !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN or trust token"}"#.as_slice(),
                );
            }
            let (tx, rx) = mpsc::channel::<Bytes>(16);
            if !*shutdown_rx.borrow() && follower {
                let follower_guard = StudyFollowerGuard::new(&receiver);
                active_tasks.spawn(pump_study_events(
                    tx,
                    receiver.study_revision_tx.subscribe(),
                    receiver.study_position_tx.subscribe(),
                    sse_stop_rx,
                    shutdown_rx,
                    SseClientGuard::new(active_sse_clients),
                    follower_guard,
                ));
            } else if !*shutdown_rx.borrow() {
                let deck_rx = receiver.subscribe_deck_state();
                let sse_guard = SseClientGuard::new(active_sse_clients);
                active_tasks.spawn(pump_cast_sse_events(
                    tx,
                    deck_rx,
                    receiver.coach_cue_tx.subscribe(),
                    sse_stop_rx,
                    shutdown_rx,
                    sse_guard,
                ));
            }
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream; charset=utf-8")
                .header("cache-control", "no-store, no-cache, must-revalidate")
                .header("x-accel-buffering", "no")
                .header("access-control-allow-origin", "*")
                .header(
                    "access-control-allow-headers",
                    "Content-Type, X-Cast-Pin, X-Cast-Token, X-Cast-Device",
                )
                .body(CastBody::Stream(rx))
                .unwrap_or_else(|_| {
                    lan_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "text/plain",
                        &[],
                        b"sse error".as_slice(),
                    )
                })
        }
        (Method::POST, "/api/cast/remote") => {
            let pin = header_str(&req, "x-cast-pin").map(str::to_string);
            let token = header_str(&req, "x-cast-token").map(str::to_string);
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(code) => {
                    return lan_response(
                        code,
                        "application/json",
                        &[],
                        br#"{"error":"invalid request body"}"#.as_slice(),
                    );
                }
            };
            if !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN or trust token"}"#.as_slice(),
                );
            }
            let action = serde_json::from_slice::<serde_json::Value>(&body_bytes)
                .ok()
                .and_then(|v| v.get("action").and_then(|a| a.as_str()).map(str::to_string))
                .unwrap_or_default();
            match receiver.dispatch_deck_command(&action) {
                Ok(ev) => {
                    let body = json!({ "ok": true, "action": ev.action }).to_string();
                    lan_response(StatusCode::OK, "application/json", &[], body)
                }
                Err(err) => {
                    let body = json!({ "error": err.message }).to_string();
                    lan_response(StatusCode::BAD_REQUEST, "application/json", &[], body)
                }
            }
        }
        (Method::POST, "/api/cast/verify") => {
            let header_pin = header_str(&req, "x-cast-pin").map(str::to_string);
            let header_token = header_str(&req, "x-cast-token").map(str::to_string);
            let header_device = header_str(&req, "x-cast-device").map(str::to_string);
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(code) => {
                    return lan_response(
                        code,
                        "application/json",
                        &[],
                        br#"{"error":"invalid request body"}"#.as_slice(),
                    );
                }
            };
            let parsed_body = serde_json::from_slice::<serde_json::Value>(&body_bytes).ok();
            let body_pin_owned = parsed_body
                .as_ref()
                .and_then(|v| v.get("pin").and_then(|p| p.as_str()).map(str::to_string));
            let body_token_owned = parsed_body.as_ref().and_then(|v| {
                v.get("trustToken")
                    .or_else(|| v.get("token"))
                    .and_then(|p| p.as_str())
                    .map(str::to_string)
            });
            let body_device_owned = parsed_body.as_ref().and_then(|v| {
                v.get("deviceName")
                    .or_else(|| v.get("device"))
                    .and_then(|p| p.as_str())
                    .map(str::to_string)
            });

            let supplied_token = header_token.as_deref().or(body_token_owned.as_deref());
            if let Some(tok) = supplied_token {
                if let Some(trusted) = receiver.verify_trust_token_locked(tok) {
                    let session_token = receiver.status().session_token;
                    let body = json!({
                        "ok": true,
                        "trusted": true,
                        "deviceId": trusted.id,
                        "deviceName": trusted.device_name,
                        "sessionToken": session_token,
                    })
                    .to_string();
                    return lan_response(StatusCode::OK, "application/json", &[], body);
                }
            }

            let supplied_pin = header_pin.as_deref().or(body_pin_owned.as_deref());
            if receiver.verify_pin_or_token(supplied_pin, None) {
                let device_name = header_device
                    .or(body_device_owned)
                    .unwrap_or_else(|| "Web Device".to_string());
                let session_token = receiver.status().session_token;
                let (device_id, trust_token) = match receiver.pair_trusted_device(&device_name) {
                    Ok((rec, tok)) => (Some(rec.id), Some(tok)),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to persist trusted cast device");
                        (None, None)
                    }
                };
                let body = json!({
                    "ok": true,
                    "trusted": trust_token.is_some(),
                    "deviceId": device_id,
                    "deviceName": sanitize_device_name(&device_name),
                    "sessionToken": session_token,
                    "trustToken": trust_token,
                })
                .to_string();
                lan_response(StatusCode::OK, "application/json", &[], body)
            } else {
                lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid pin or trust token"}"#.as_slice(),
                )
            }
        }
        (Method::POST, "/api/cast/frame") => {
            let pin = header_str(&req, "x-cast-pin").map(str::to_string);
            let token = header_str(&req, "x-cast-token").map(str::to_string);
            if !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN"}"#.as_slice(),
                );
            }
            let device = header_str(&req, "x-cast-device")
                .unwrap_or("Web Device")
                .to_string();
            let ct = header_str(&req, "content-type").map(str::to_string);
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(StatusCode::PAYLOAD_TOO_LARGE) => {
                    return lan_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "application/json",
                        &[],
                        br#"{"error":"payload exceeds 4 MB limit"}"#.as_slice(),
                    );
                }
                Err(code) => {
                    return lan_response(
                        code,
                        "application/json",
                        &[],
                        br#"{"error":"failed to read frame body"}"#.as_slice(),
                    );
                }
            };
            match receiver
                .ingest_frame_async(&device, ct.as_deref(), body_bytes)
                .await
            {
                Ok(ev) => {
                    let body = json!({
                        "ok": true,
                        "frameSeq": ev.frame_seq,
                        "capturedSnapshot": ev.captured_new_snapshot,
                        "snapshotCount": ev.captured_count,
                    })
                    .to_string();
                    lan_response(StatusCode::OK, "application/json", &[], body)
                }
                Err(err) => {
                    let status = if matches!(err.code, protocol::ErrorCode::PayloadTooLarge) {
                        StatusCode::PAYLOAD_TOO_LARGE
                    } else {
                        StatusCode::BAD_REQUEST
                    };
                    let body = json!({ "error": err.message }).to_string();
                    lan_response(status, "application/json", &[], body)
                }
            }
        }
        (Method::POST, "/api/cast/transcript") => {
            let pin = header_str(&req, "x-cast-pin").map(str::to_string);
            let token = header_str(&req, "x-cast-token").map(str::to_string);
            if !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN"}"#.as_slice(),
                );
            }
            let device = header_str(&req, "x-cast-device")
                .unwrap_or("Web Device")
                .to_string();
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) if b.len() <= 16 * 1024 => b,
                Ok(_) => {
                    return lan_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "application/json",
                        &[],
                        br#"{"error":"transcript payload exceeds 16 KB limit"}"#.as_slice(),
                    );
                }
                Err(code) => {
                    return lan_response(
                        code,
                        "application/json",
                        &[],
                        br#"{"error":"failed to read transcript body"}"#.as_slice(),
                    );
                }
            };
            let parsed = match serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                Ok(v) => v,
                Err(_) => {
                    return lan_response(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        &[],
                        br#"{"error":"invalid JSON transcript payload"}"#.as_slice(),
                    );
                }
            };
            let text = parsed
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let is_final = parsed
                .get("isFinal")
                .or_else(|| parsed.get("is_final"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let started_at_ms = parsed
                .get("startedAtMs")
                .or_else(|| parsed.get("started_at_ms"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let ended_at_ms = parsed
                .get("endedAtMs")
                .or_else(|| parsed.get("ended_at_ms"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let source = parsed
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("cast_sender");
            match receiver.ingest_transcript(&device, source, text, is_final, started_at_ms, ended_at_ms) {
                Ok(ev) => {
                    let body = json!({
                        "ok": true,
                        "isFinal": ev.is_final,
                        "text": ev.text,
                    })
                    .to_string();
                    lan_response(StatusCode::OK, "application/json", &[], body)
                }
                Err(err) => {
                    let body = json!({ "error": err.message }).to_string();
                    lan_response(StatusCode::BAD_REQUEST, "application/json", &[], body)
                }
            }
        }
        (Method::POST, "/api/cast/webrtc/offer") => {
            let query_pin = query.as_deref().and_then(|q| query_param(q, "pin"));
            let pin = header_str(&req, "x-cast-pin")
                .map(str::to_string)
                .or(query_pin);
            let token = header_str(&req, "x-cast-token").map(str::to_string);
            if !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN"}"#.as_slice(),
                );
            }
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(status) => {
                    return lan_response(
                        status,
                        "application/json",
                        &[],
                        br#"{"error":"request body too large or unreadable"}"#.as_slice(),
                    );
                }
            };
            let parsed: serde_json::Value = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(_) => {
                    return lan_response(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        &[],
                        br#"{"error":"expected JSON body with sdp"}"#.as_slice(),
                    );
                }
            };
            let Some(offer_sdp) = parsed.get("sdp").and_then(serde_json::Value::as_str) else {
                return lan_response(
                    StatusCode::BAD_REQUEST,
                    "application/json",
                    &[],
                    br#"{"error":"missing sdp field"}"#.as_slice(),
                );
            };
            let device_name = parsed
                .get("deviceName")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Chromebook");
            match receiver.accept_webrtc_offer(offer_sdp, device_name).await {
                Ok(answer_sdp) => {
                    let body = json!({ "type": "answer", "sdp": answer_sdp }).to_string();
                    lan_response(StatusCode::OK, "application/json", &[], body)
                }
                Err(err) => {
                    let body = json!({ "error": err.message }).to_string();
                    lan_response(StatusCode::BAD_REQUEST, "application/json", &[], body)
                }
            }
        }
        (Method::POST, "/api/cast/disconnect") => {
            let query_pin = query.as_deref().and_then(|q| query_param(q, "pin"));
            let pin = header_str(&req, "x-cast-pin")
                .map(str::to_string)
                .or(query_pin);
            let token = header_str(&req, "x-cast-token").map(str::to_string);
            if !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref()) {
                return lan_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[],
                    br#"{"error":"invalid or missing cast PIN"}"#.as_slice(),
                );
            }
            let webrtc_session = {
                let mut slot = receiver.active_webrtc.lock().await;
                slot.take()
            };
            if let Some(mut session) = webrtc_session {
                session.stop().await;
            }
            receiver.handle_sender_disconnected();
            lan_response(
                StatusCode::OK,
                "application/json",
                &[],
                br#"{"ok":true}"#.as_slice(),
            )
        }

        // ---- Protocol 2: Honest AirPlay Photo/Slideshow HTTP Receiver ----
        (Method::GET, "/server-info") => {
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
                   <key>features</key><integer>{AIRPLAY_HONEST_FEATURES_MASK}</integer>\n\
                   <key>macAddress</key><string>{mac}</string>\n\
                   <key>model</key><string>AppleTV3,2</string>\n\
                   <key>protovers</key><string>1.0</string>\n\
                   <key>srcvers</key><string>220.68</string>\n\
                   <key>vv</key><integer>2</integer>\n\
                 </dict>\n\
                 </plist>\n"
            );
            lan_response(StatusCode::OK, "text/x-apple-plist+xml", &[], plist)
        }
        (Method::PUT, "/photo") => {
            if let Some(resp) = enforce_airplay_trust(&req, peer_ip, &receiver) {
                return resp;
            }
            let device = header_str(&req, "x-cast-device")
                .or_else(|| header_str(&req, "x-apple-device-id"))
                .map(|s| format!("AirPlay ({})", sanitize_device_name(s)))
                .unwrap_or_else(|| "AirPlay Device".to_string());
            let ct = header_str(&req, "content-type").map(str::to_string);
            let body_bytes = match collect_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(StatusCode::PAYLOAD_TOO_LARGE) => {
                    return lan_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "text/plain",
                        &[],
                        b"payload exceeds 4 MB limit".as_slice(),
                    );
                }
                Err(code) => {
                    return lan_response(code, "text/plain", &[], b"bad request".as_slice());
                }
            };
            match receiver
                .ingest_frame_async(&device, ct.as_deref(), body_bytes)
                .await
            {
                Ok(_) => lan_response(StatusCode::OK, "text/plain", &[], Bytes::new()),
                Err(err) => {
                    let status = if matches!(err.code, protocol::ErrorCode::PayloadTooLarge) {
                        StatusCode::PAYLOAD_TOO_LARGE
                    } else {
                        StatusCode::BAD_REQUEST
                    };
                    lan_response(status, "text/plain", &[], err.message)
                }
            }
        }
        (Method::POST, "/play") => {
            if let Some(resp) = enforce_airplay_trust(&req, peer_ip, &receiver) {
                return resp;
            }
            let device = header_str(&req, "user-agent")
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
            lan_response(StatusCode::OK, "text/plain", &[], Bytes::new())
        }
        (Method::POST, "/stop") => {
            receiver.mark_disconnected();
            lan_response(StatusCode::OK, "text/plain", &[], Bytes::new())
        }
        (Method::GET | Method::POST, "/scrub") => lan_response(
            StatusCode::OK,
            "text/parameters",
            &[],
            b"duration: 0.000000\nposition: 0.000000\n".as_slice(),
        ),

        // ---- Protocol 3: Chromecast / DIAL Discovery ----
        (Method::GET, "/ssdp/device-desc.xml") => {
            let (lan_ip, port, uuid, display_name) = {
                let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    guard.lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string()),
                    guard.port.unwrap_or(0),
                    guard.device_uuid.clone(),
                    guard.display_name.clone(),
                )
            };
            let friendly_name = xml_escape(&display_name);
            let app_url = format!("http://{lan_ip}:{port}/apps/");
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <root xmlns=\"urn:schemas-upnp-org:device-1-0\">\n\
                   <specVersion><major>1</major><minor>0</minor></specVersion>\n\
                   <device>\n\
                     <deviceType>urn:dial-multiscreen-org:device:dial:1</deviceType>\n\
                     <friendlyName>{friendly_name}</friendlyName>\n\
                     <manufacturer>Didactum</manufacturer>\n\
                     <modelName>Didactum Study Receiver</modelName>\n\
                     <UDN>uuid:{uuid}</UDN>\n\
                     <presentationURL>http://{lan_ip}:{port}/cast</presentationURL>\n\
                   </device>\n\
                 </root>\n"
            );
            lan_response(
                StatusCode::OK,
                "application/xml; charset=utf-8",
                &[("Application-URL", &app_url)],
                xml,
            )
        }
        (Method::GET, "/apps/Didactum") => {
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
            lan_response(StatusCode::OK, "application/xml; charset=utf-8", &[], xml)
        }
        (Method::POST, "/apps/Didactum") => {
            let (lan_ip, port) = {
                let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    guard.lan_ip.clone().unwrap_or_else(|| "127.0.0.1".to_string()),
                    guard.port.unwrap_or(0),
                )
            };
            let loc = format!("http://{lan_ip}:{port}/apps/Didactum/run");
            lan_response(
                StatusCode::CREATED,
                "text/plain",
                &[("LOCATION", &loc)],
                Bytes::new(),
            )
        }
        (Method::DELETE, "/apps/Didactum/run") => {
            receiver.mark_disconnected();
            lan_response(StatusCode::OK, "text/plain", &[], Bytes::new())
        }
        _ => lan_response(
            StatusCode::NOT_FOUND,
            "text/plain",
            &[],
            b"not found".as_slice(),
        ),
    }
}

/* ---------------- Dedicated Loopback-Only MJPEG & Snapshot Server ---------------- */

async fn run_loopback_server(
    listener: TcpListener,
    loopback_port: u16,
    receiver: Arc<CastReceiver>,
    shutdown_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
) {
    run_loopback_server_with_limit(
        listener,
        loopback_port,
        receiver,
        shutdown_rx,
        active_tasks,
        MAX_CONNECTIONS,
    )
    .await;
}

async fn run_loopback_server_with_limit(
    listener: TcpListener,
    loopback_port: u16,
    receiver: Arc<CastReceiver>,
    mut shutdown_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
    max_connections: usize,
) {
    let loopback_permits = Arc::new(Semaphore::new(max_connections));
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        if !peer.ip().is_loopback() {
                            continue;
                        }
                        let Ok(permit) = loopback_permits.clone().try_acquire_owned() else {
                            tracing::warn!("cast loopback server is at its connection limit");
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let rx = Arc::clone(&receiver);
                        let mut conn_shutdown = shutdown_rx.clone();
                        let conn_tasks = Arc::clone(&active_tasks);
                        active_tasks.spawn(async move {
                            let _permit = permit;
                            let mut builder = http1::Builder::new();
                            builder
                                .keep_alive(true)
                                .timer(TokioTimer::new())
                                .header_read_timeout(HTTP_READ_TIMEOUT);
                            let service_shutdown = conn_shutdown.clone();
                            let service = service_fn(move |req| {
                                let rx = Arc::clone(&rx);
                                let sd = service_shutdown.clone();
                                let tasks = Arc::clone(&conn_tasks);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_loopback_request(req, loopback_port, rx, sd, tasks).await,
                                    )
                                }
                            });
                            let conn = builder.serve_connection(TokioIo::new(stream), service);
                            tokio::select! {
                                res = conn => {
                                    if let Err(err) = res {
                                        tracing::debug!(error = %err, "cast loopback connection ended");
                                    }
                                }
                                _ = async {
                                    while !*conn_shutdown.borrow() {
                                        if conn_shutdown.changed().await.is_err() {
                                            break;
                                        }
                                    }
                                } => {}
                            }
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "cast loopback accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

fn is_valid_loopback_host(host: Option<&str>, loopback_port: u16) -> bool {
    let Some(raw) = host else {
        return false;
    };
    let trimmed = raw.trim();
    let ip_host = format!("127.0.0.1:{loopback_port}");
    let local_host = format!("localhost:{loopback_port}");
    trimmed.eq_ignore_ascii_case(&ip_host) || trimmed.eq_ignore_ascii_case(&local_host)
}

fn loopback_error(status: StatusCode, msg: &'static str) -> Response<CastBody> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(CastBody::from_bytes(msg.as_bytes()))
        .unwrap_or_else(|_| Response::new(CastBody::from_bytes(Bytes::new())))
}

async fn handle_loopback_request(
    req: Request<Incoming>,
    loopback_port: u16,
    receiver: Arc<CastReceiver>,
    shutdown_rx: watch::Receiver<bool>,
    active_tasks: Arc<ConnectionTaskRegistry>,
) -> Response<CastBody> {
    if !is_valid_loopback_host(header_str(&req, "host"), loopback_port) {
        return loopback_error(StatusCode::FORBIDDEN, "forbidden host");
    }

    if *req.method() != Method::GET {
        return loopback_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let path = req.uri().path();
    let Some(rest) = path.strip_prefix("/loopback/") else {
        return loopback_error(StatusCode::NOT_FOUND, "not found");
    };
    let Some((token, tail)) = rest.split_once('/') else {
        return loopback_error(StatusCode::UNAUTHORIZED, "missing stream token");
    };

    if !receiver.verify_stream_token(token) {
        return loopback_error(StatusCode::UNAUTHORIZED, "invalid stream token");
    }

    if tail == "frame.jpg" {
        let latest = {
            let guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.last_frame.clone()
        };
        return match latest {
            Some(frame) => {
                let payload = Bytes::from_owner(ArcBytes(Arc::clone(&frame.bytes)));
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", frame.mime_type.as_str())
                    .header("cache-control", "no-store, no-cache, must-revalidate")
                    .header("pragma", "no-cache")
                    .header("x-frame-seq", frame.frame_seq.to_string())
                    .header("x-content-type-options", "nosniff")
                    .header("access-control-allow-origin", "*")
                    .body(CastBody::from_bytes(payload))
                    .unwrap_or_else(|_| {
                        loopback_error(StatusCode::INTERNAL_SERVER_ERROR, "frame error")
                    })
            }
            None => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header("content-type", "text/plain; charset=utf-8")
                .header("cache-control", "no-store")
                .header("x-content-type-options", "nosniff")
                .header("access-control-allow-origin", "*")
                .body(CastBody::from_bytes(b"no frame available".as_slice()))
                .unwrap_or_else(|_| loopback_error(StatusCode::NOT_FOUND, "no frame available")),
        };
    }

    if tail == "stream.mjpeg" {
        let (tx, rx) = mpsc::channel::<Bytes>(6);
        if !*shutdown_rx.borrow() {
            let live_rx = receiver.subscribe_live_frame();
            active_tasks.spawn(pump_mjpeg_frames(tx, live_rx, shutdown_rx));
        }
        let content_type = format!("multipart/x-mixed-replace; boundary={MJPEG_BOUNDARY}");
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", content_type)
            .header("cache-control", "no-store, no-cache, must-revalidate")
            .header("pragma", "no-cache")
            .header("x-content-type-options", "nosniff")
            .body(CastBody::Stream(rx))
            .unwrap_or_else(|_| loopback_error(StatusCode::INTERNAL_SERVER_ERROR, "stream error"));
    }

    if let Some(snap_id) = tail.strip_prefix("snap/") {
        if snap_id.is_empty() || snap_id.contains('/') || snap_id.contains("..") {
            return loopback_error(StatusCode::BAD_REQUEST, "invalid snapshot id");
        }
        return match receiver.get_snapshot_async(snap_id).await {
            Ok((snap, bytes)) => Response::builder()
                .status(StatusCode::OK)
                .header("content-type", snap.mime_type)
                .header("cache-control", "private, max-age=3600")
                .header("x-content-type-options", "nosniff")
                .body(CastBody::from_bytes(bytes))
                .unwrap_or_else(|_| {
                    loopback_error(StatusCode::INTERNAL_SERVER_ERROR, "snapshot error")
                }),
            Err(_) => loopback_error(StatusCode::NOT_FOUND, "snapshot not found"),
        };
    }

    loopback_error(StatusCode::NOT_FOUND, "not found")
}

async fn send_chunk_or_stop(
    tx: &mpsc::Sender<Bytes>,
    chunk: Bytes,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        res = tx.send(chunk) => res.is_ok(),
        res = shutdown_rx.changed() => {
            let _ = res;
            false
        }
    }
}

async fn pump_cast_sse_events(
    tx: mpsc::Sender<Bytes>,
    mut deck_rx: watch::Receiver<Option<DeckState>>,
    mut cue_rx: watch::Receiver<Option<CoachCue>>,
    mut sse_stop_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    _sse_guard: SseClientGuard,
) {
    const SSE_STOP_EVENT: Bytes = Bytes::from_static(b"event: stop\ndata: {\"reason\":\"stopped\"}\n\n");

    let format_deck_event = |state: &Option<DeckState>| -> Bytes {
        let data = serde_json::to_string(state).unwrap_or_else(|_| "null".to_string());
        Bytes::from(format!("event: deck\ndata: {data}\n\n"))
    };

    let format_cue_event = |cue: &Option<CoachCue>| -> Bytes {
        let data = serde_json::to_string(cue).unwrap_or_else(|_| "null".to_string());
        Bytes::from(format!("event: coach_cue\ndata: {data}\n\n"))
    };

    if *sse_stop_rx.borrow() {
        let _ = timeout(STOP_SSE_FLUSH_TIMEOUT, tx.send(SSE_STOP_EVENT)).await;
        return;
    }

    // Immediately push current live deck state upon SSE connect.
    let initial = deck_rx.borrow_and_update().clone();
    if !send_chunk_or_stop(&tx, format_deck_event(&initial), &mut shutdown_rx).await {
        return;
    }
    // A sender clears its card on every (re)connect, so only a standing note needs sending.
    let cue = cue_rx.borrow_and_update().clone();
    if cue.is_some() && !send_chunk_or_stop(&tx, format_cue_event(&cue), &mut shutdown_rx).await {
        return;
    }

    loop {
        tokio::select! {
            biased;
            res = sse_stop_rx.changed() => {
                if res.is_err() || *sse_stop_rx.borrow() {
                    let _ = timeout(STOP_SSE_FLUSH_TIMEOUT, tx.send(SSE_STOP_EVENT)).await;
                    break;
                }
            }
            _ = tx.closed() => break,
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            res = deck_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let next = deck_rx.borrow_and_update().clone();
                if !send_chunk_or_stop(&tx, format_deck_event(&next), &mut shutdown_rx).await {
                    break;
                }
            }
            res = cue_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let next = cue_rx.borrow_and_update().clone();
                if !send_chunk_or_stop(&tx, format_cue_event(&next), &mut shutdown_rx).await {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(15)) => {
                if !send_chunk_or_stop(&tx, Bytes::from_static(b": keepalive\n\n"), &mut shutdown_rx).await {
                    break;
                }
            }
        }
    }
}

async fn pump_study_events(
    tx: mpsc::Sender<Bytes>,
    mut lesson_rx: watch::Receiver<Option<u64>>,
    mut position_rx: watch::Receiver<Option<StudyPosition>>,
    mut sse_stop_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    _sse_guard: SseClientGuard,
    _follower_guard: StudyFollowerGuard,
) {
    let lesson = |revision: Option<u64>| {
        Bytes::from(format!("event: lesson\ndata: {}\n\n", json!({ "revision": revision })))
    };
    let deck = |at: StudyPosition| {
        let data = serde_json::to_string(&at).unwrap_or_else(|_| "null".to_string());
        Bytes::from(format!("event: deck\ndata: {data}\n\n"))
    };

    let revision = *lesson_rx.borrow_and_update();
    if !send_chunk_or_stop(&tx, lesson(revision), &mut shutdown_rx).await {
        return;
    }
    let at = *position_rx.borrow_and_update();
    if let Some(at) = at {
        if !send_chunk_or_stop(&tx, deck(at), &mut shutdown_rx).await {
            return;
        }
    }

    loop {
        let chunk = tokio::select! {
            biased;
            res = sse_stop_rx.changed() => {
                if res.is_ok() && !*sse_stop_rx.borrow() {
                    continue;
                }
                let stop = Bytes::from_static(b"event: stop\ndata: {\"reason\":\"stopped\"}\n\n");
                let _ = timeout(STOP_SSE_FLUSH_TIMEOUT, tx.send(stop)).await;
                break;
            }
            _ = tx.closed() => break,
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = lesson_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let next = *lesson_rx.borrow_and_update();
                lesson(next)
            }
            res = position_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let next = *position_rx.borrow_and_update();
                let Some(at) = next else { continue };
                deck(at)
            }
            _ = tokio::time::sleep(Duration::from_secs(15)) => Bytes::from_static(b": keepalive\n\n"),
        };
        if !send_chunk_or_stop(&tx, chunk, &mut shutdown_rx).await {
            break;
        }
    }
}

/// `GET /study`: the shared lesson for anyone holding the share key, the PIN or a trust token.
/// The page is generated code, so it is sandboxed into an origin of its own.
fn study_response(req: &Request<Incoming>, query: Option<&str>, receiver: &CastReceiver) -> Response<CastBody> {
    let param = |name: &str| query.and_then(|q| query_param(q, name));
    let pin = header_str(req, "x-cast-pin").map(str::to_string).or_else(|| param("pin"));
    let token = header_str(req, "x-cast-token").map(str::to_string).or_else(|| param("token"));
    let refuse = |status, text: &'static str| {
        lan_response(status, "text/plain; charset=utf-8", &[("Cache-Control", "no-store")], text)
    };
    if !receiver.verify_study_key(param("key").as_deref())
        && !receiver.verify_pin_or_token(pin.as_deref(), token.as_deref())
    {
        return refuse(StatusCode::UNAUTHORIZED, "Open the link or scan the code shown on the Mac.");
    }
    let Some(share) = receiver.study_share() else {
        return refuse(StatusCode::NOT_FOUND, "Nothing is being shared.");
    };
    let download = param("download").is_some();
    let page = if download {
        share.page.clone()
    } else {
        match cast_study::live_page(&share, header_str(req, "host").unwrap_or_default()) {
            Some(page) => page,
            None => return refuse(StatusCode::BAD_REQUEST, "bad host"),
        }
    };
    let attachment = format!("attachment; filename=\"{}\"", share.filename);
    let mut headers = vec![
        (
            "Content-Security-Policy",
            "sandbox allow-scripts allow-forms allow-modals allow-downloads",
        ),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
    ];
    if download {
        headers.push(("Content-Disposition", attachment.as_str()));
    }
    lan_response(StatusCode::OK, "text/html; charset=utf-8", &headers, page)
}

async fn pump_mjpeg_frames(
    tx: mpsc::Sender<Bytes>,
    mut live_rx: watch::Receiver<Option<Arc<LiveFrame>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut last_sent_seq: u64 = 0;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let current = live_rx.borrow_and_update().clone();
        if let Some(frame) = current {
            if frame.frame_seq != last_sent_seq {
                last_sent_seq = frame.frame_seq;
                let header = Bytes::from(format!(
                    "--{MJPEG_BOUNDARY}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
                    frame.mime_type,
                    frame.bytes.len()
                ));
                let payload = Bytes::from_owner(ArcBytes(Arc::clone(&frame.bytes)));
                let trailer = Bytes::from_static(b"\r\n");

                if !send_chunk_or_stop(&tx, header, &mut shutdown_rx).await
                    || !send_chunk_or_stop(&tx, payload, &mut shutdown_rx).await
                    || !send_chunk_or_stop(&tx, trailer, &mut shutdown_rx).await
                {
                    break;
                }
            }
        }

        tokio::select! {
            _ = tx.closed() => break,
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            res = live_rx.changed() => {
                if res.is_err() {
                    break;
                }
            }
        }
    }
}

/* ---------------- Bonjour (macOS) & SSDP (DIAL) Discovery ---------------- */

fn hash_trust_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn load_trusted_devices(path: &Path) -> Vec<TrustedCastDevice> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<TrustedCastDevice>>(&bytes)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| !d.token_hash.trim().is_empty())
        .take(MAX_TRUSTED_DEVICES)
        .collect()
}

fn persist_trusted_devices(path: &Path, devices: &[TrustedCastDevice]) -> Result<(), ApiError> {
    protocol::fs::write_json_atomic(path, devices, protocol::fs::JsonFileMode::Private0600)
}

/// Checks whether a peer IP address belongs to the local network (loopback, RFC 1918 private,
/// link-local, or IPv6 ULA/link-local) for enforcing the AirPlay LAN trust policy.
pub fn is_local_lan_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

fn enforce_airplay_trust(
    req: &Request<Incoming>,
    peer_ip: IpAddr,
    receiver: &CastReceiver,
) -> Option<Response<CastBody>> {
    let policy = receiver
        .inner
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .airplay_policy;
    let pin = header_str(req, "x-cast-pin");
    let token = header_str(req, "x-cast-token");
    match policy {
        AirPlayTrustPolicy::Disabled => Some(lan_response(
            StatusCode::FORBIDDEN,
            "text/plain",
            &[],
            b"airplay disabled by trust policy".as_slice(),
        )),
        AirPlayTrustPolicy::PairedOnly => {
            if receiver.verify_pin_or_token(pin, token) {
                None
            } else {
                Some(lan_response(
                    StatusCode::UNAUTHORIZED,
                    "text/plain",
                    &[],
                    b"airplay requires paired device or pin".as_slice(),
                ))
            }
        }
        AirPlayTrustPolicy::LanPeers => {
            if !is_local_lan_peer(peer_ip) {
                return Some(lan_response(
                    StatusCode::FORBIDDEN,
                    "text/plain",
                    &[],
                    b"airplay restricted to local network peers".as_slice(),
                ));
            }
            if (pin.is_some() || token.is_some()) && !receiver.verify_pin_or_token(pin, token) {
                return Some(lan_response(
                    StatusCode::UNAUTHORIZED,
                    "text/plain",
                    &[],
                    b"invalid pin or trust token".as_slice(),
                ));
            }
            None
        }
    }
}

/// Builds the macOS `dns-sd` registration argument lists for honest AirPlay Photo/Slideshow
/// (never advertising the unsupported Screen Mirroring bit) and `_didactum-cast._tcp` using
/// [`default_cast_display_name`].
pub fn build_bonjour_registration_specs(
    port: u16,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
) -> Vec<Vec<String>> {
    build_bonjour_registration_specs_for_display_name(
        &default_cast_display_name(),
        port,
        mac_address,
        airplay_policy,
    )
}

/// Locates the standalone `didactum-airplay-bridge` sidecar binary:
/// 1. `DIDACTUM_AIRPLAY_BRIDGE_BIN` environment override (when pointing to an existing file).
/// 2. Sibling of `std::env::current_exe()` (`<exe_dir>/didactum-airplay-bridge`), which covers
///    `Didactum.app/Contents/MacOS/didactum-airplay-bridge` in release bundles and
///    `target/{debug,release}/didactum-airplay-bridge` in dev.
pub fn find_airplay_bridge_binary() -> Option<PathBuf> {
    let env_override = std::env::var(ENV_AIRPLAY_BRIDGE_BIN).ok();
    let current_exe = std::env::current_exe().ok();
    find_airplay_bridge_binary_with(env_override.as_deref(), current_exe.as_deref())
}

fn find_airplay_bridge_binary_with(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(exe_dir) = current_exe.and_then(Path::parent) {
        let sibling = exe_dir.join(AIRPLAY_BRIDGE_BINARY_NAME);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    None
}

fn resolve_airplay_bridge_binary(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return path.is_file().then(|| path.to_path_buf());
    }
    find_airplay_bridge_binary()
}

async fn sleep_or_shutdown(delay: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = shutdown_rx.changed() => *shutdown_rx.borrow(),
        _ = tokio::time::sleep(delay) => *shutdown_rx.borrow(),
    }
}

fn spawn_airplay_bridge_sidecar(
    bin: &Path,
    display_name: &str,
    socket_path: &Path,
    mac_address: &str,
) -> Option<Child> {
    let advertised = sanitize_display_name(display_name);
    let sock_arg = socket_path.to_string_lossy().into_owned();
    match tokio::process::Command::new(bin)
        .args([
            "--name",
            &advertised,
            "--socket",
            &sock_arg,
            "--hwaddr",
            mac_address,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(mut child) => {
            if let Some(stderr) = child.stderr.take() {
                tokio::spawn(async move {
                    use tokio::io::{AsyncBufReadExt, BufReader};
                    let mut lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            tracing::warn!(sidecar = "didactum-airplay-bridge", "{trimmed}");
                        }
                    }
                });
            }
            tracing::info!(
                bin = %bin.display(),
                name = %advertised,
                socket = %socket_path.display(),
                "spawned didactum-airplay-bridge sidecar"
            );
            Some(child)
        }
        Err(err) => {
            tracing::warn!(
                bin = %bin.display(),
                error = %err,
                "failed to spawn didactum-airplay-bridge sidecar; falling back to AirPlay Photo Bonjour"
            );
            None
        }
    }
}

/// Gracefully stops any running `didactum-airplay-bridge` child and respawns it when AirPlay is
/// enabled and discovery is active. Returns `advertise_airplay` for `DiscoveryRuntime` (`false`
/// when the sidecar owns `_airplay._tcp` + `_raop._tcp`, `true` when falling back).
async fn restart_airplay_sidecar(
    sidecar_arc: &Arc<tokio::sync::Mutex<Option<Child>>>,
    bin_override: Option<&Path>,
    display_name: &str,
    socket_path: Option<&Path>,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
    no_discovery: bool,
) -> bool {
    let mut sc = sidecar_arc.lock().await;
    if let Some(existing) = sc.take() {
        terminate_children_gracefully(vec![existing], AIRPLAY_BRIDGE_SIGTERM_GRACE).await;
    }
    if airplay_policy != AirPlayTrustPolicy::Disabled && !no_discovery {
        if let Some(sock) = socket_path {
            if let Some(bin) = resolve_airplay_bridge_binary(bin_override) {
                *sc = spawn_airplay_bridge_sidecar(&bin, display_name, sock, mac_address);
            }
        }
    }
    sc.is_none()
}

/// Builds the macOS `dns-sd` registration argument lists advertising `display_name` (sanitized,
/// max 48 chars, fallback [`default_cast_display_name`]) on `_airplay._tcp` and `_didactum-cast._tcp`, while
/// keeping `AIRPLAY_HONEST_FEATURES_MASK = 0x22` intact.
pub fn build_bonjour_registration_specs_for_display_name(
    display_name: &str,
    port: u16,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
) -> Vec<Vec<String>> {
    build_bonjour_registration_specs_with_airplay(
        display_name,
        port,
        mac_address,
        airplay_policy,
        true,
    )
}

fn build_bonjour_registration_specs_with_airplay(
    display_name: &str,
    port: u16,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
    advertise_airplay: bool,
) -> Vec<Vec<String>> {
    build_bonjour_registration_specs_with_airplay_and_ip(
        display_name,
        port,
        mac_address,
        airplay_policy,
        advertise_airplay,
        None,
    )
}

fn build_bonjour_registration_specs_with_airplay_and_ip(
    display_name: &str,
    port: u16,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
    advertise_airplay: bool,
    lan_ip: Option<&str>,
) -> Vec<Vec<String>> {
    let advertised = sanitize_display_name(display_name);
    let port_str = port.to_string();
    let mut specs = Vec::new();
    if advertise_airplay && airplay_policy != AirPlayTrustPolicy::Disabled {
        specs.push(vec![
            "-R".into(),
            advertised.clone(),
            "_airplay._tcp".into(),
            "local".into(),
            port_str.clone(),
            format!("deviceid={mac_address}"),
            format!("features=0x{AIRPLAY_HONEST_FEATURES_MASK:X}"),
            "flags=0x4".into(),
            "model=AppleTV3,2".into(),
            "srcvers=220.68".into(),
            "vv=2".into(),
        ]);
    }
    let mut didactum_spec = vec![
        "-R".into(),
        advertised,
        protocol::brand::CAST_SERVICE.into(),
        "local".into(),
        port_str,
        "path=/cast".into(),
        "version=1".into(),
    ];
    if let Some(ip) = lan_ip
        .map(str::trim)
        .filter(|s| s.parse::<Ipv4Addr>().is_ok_and(|v4| !v4.is_loopback() && !v4.is_unspecified()))
    {
        didactum_spec.push(format!("ip={ip}"));
    }
    specs.push(didactum_spec);
    specs
}

#[cfg(target_os = "macos")]
fn spawn_macos_bonjour(
    dnssd_bin_override: Option<&Path>,
    display_name: &str,
    port: u16,
    mac_address: &str,
    airplay_policy: AirPlayTrustPolicy,
    advertise_airplay: bool,
    lan_ip: Option<&str>,
) -> Vec<DnssdChild> {
    let specs = build_bonjour_registration_specs_with_airplay_and_ip(
        display_name,
        port,
        mac_address,
        airplay_policy,
        advertise_airplay,
        lan_ip,
    );
    let bin = dnssd_bin_override.unwrap_or_else(|| Path::new("/usr/bin/dns-sd"));

    let mut children = Vec::new();
    for args in specs {
        let is_airplay = args.iter().any(|arg| arg == "_airplay._tcp");
        match tokio::process::Command::new(bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => children.push(DnssdChild { is_airplay, child }),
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

pub(crate) fn detect_lan_ipv4() -> Ipv4Addr {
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

/// Drops control characters and bounds `raw` to one Bonjour instance name.
fn bounded_name(raw: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    for c in raw.trim().chars().filter(|c| !c.is_control()).take(max_chars) {
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_string()
}

/// The name macOS calls this computer, when it can be read.
pub(crate) fn computer_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let name = bounded_name(
                    &String::from_utf8_lossy(&out.stdout),
                    MAX_DISPLAY_NAME_CHARS,
                    MAX_DISPLAY_NAME_BYTES,
                );
                return (!name.is_empty()).then_some(name);
            }
        }
    }
    None
}

/// `"Didactum (<computer>)"`, so two Macs in one room never advertise the same name.
fn format_default_display_name(computer: Option<&str>) -> String {
    const PREFIX: &str = "Didactum (";
    let computer = bounded_name(
        computer.unwrap_or_default(),
        MAX_DISPLAY_NAME_CHARS - PREFIX.len() - 1,
        MAX_DISPLAY_NAME_BYTES - PREFIX.len() - 1,
    );
    if computer.is_empty() {
        "Didactum Mac".to_string()
    } else {
        format!("{PREFIX}{computer})")
    }
}

/// Default display name advertised over Bonjour, DIAL, and `/api/cast/info`.
pub fn default_cast_display_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| format_default_display_name(computer_name().as_deref()))
        .clone()
}

/// Sanitizes a Cast display name (`<= 48` chars and 63 bytes, strips control characters, falls
/// back to [`default_cast_display_name`] when blank).
pub fn sanitize_display_name(raw: &str) -> String {
    let cleaned = bounded_name(raw, MAX_DISPLAY_NAME_CHARS, MAX_DISPLAY_NAME_BYTES);
    if cleaned.is_empty() {
        default_cast_display_name()
    } else {
        cleaned
    }
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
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

/// The type of a cast frame: what its bytes say, else what the sender declared.
fn frame_mime(bytes: &[u8], content_type: Option<&str>) -> Option<&'static str> {
    if let Some(mime) = protocol::constants::files::sniff_image_mime(bytes) {
        return Some(mime);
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

/// Computes a spatial visual fingerprint of an encoded JPEG/PNG/HEIC/WebP frame:
/// - Decodes a 16×16 8-bit grayscale luma grid via hardware macOS ImageIO DCT scaling (<0.5ms)
///   with a pure-Rust fallback off macOS.
/// - Derives a true spatial 9×8 horizontal-gradient 64-bit `dhash` resistant to JPEG recompression.
/// - Retains the 16×16 luma grid for 4×4 tile SAD localized-edit detection (e.g. small corner handwriting).
pub fn compute_frame_signature(bytes: &[u8]) -> FrameSignature {
    if bytes.is_empty() {
        return FrameSignature {
            dhash: 0,
            luma: None,
        };
    }
    if let Some(luma) = tutor::frame_luma_grid(bytes) {
        let dhash = spatial_dhash_from_luma(&luma);
        return FrameSignature {
            dhash,
            luma: Some(luma),
        };
    }
    // Fallback for undecodable synthetic payloads: deterministic 64-bit digest.
    let digest = Sha256::digest(bytes);
    let dhash = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    FrameSignature { dhash, luma: None }
}

/// Computes a true spatial 9×8 horizontal-gradient 64-bit perceptual difference hash (dHash)
/// from a 16×16 8-bit grayscale luma grid using exact integer area-box resampling.
pub fn spatial_dhash_from_luma(luma: &[u8; 256]) -> u64 {
    let mut grid = [[0u32; 9]; 8];
    for (r, row) in grid.iter_mut().enumerate() {
        let y0 = r * 2;
        let y1 = y0 + 1;
        for (c, cell) in row.iter_mut().enumerate() {
            // Map 16 source columns evenly into 9 target columns in 144-unit space (16 * 9).
            let span_start = c * 16;
            let span_end = (c + 1) * 16;
            let mut weighted_sum = 0u32;
            let x_first = span_start / 9;
            let x_last = (span_end - 1) / 9;
            for x in x_first..=x_last {
                let px_start = x * 9;
                let px_end = px_start + 9;
                let overlap = px_end.min(span_end).saturating_sub(px_start.max(span_start)) as u32;
                let two_row_luma = u32::from(luma[y0 * 16 + x]) + u32::from(luma[y1 * 16 + x]);
                weighted_sum += two_row_luma * overlap;
            }
            // Total weight per cell is 2 rows * 16 units = 32; keep scaled sum for full precision.
            *cell = weighted_sum;
        }
    }

    let mut hash = 0u64;
    for (r, row) in grid.iter().enumerate() {
        for c in 0..8 {
            if row[c] < row[c + 1] {
                hash |= 1u64 << (r * 8 + c);
            }
        }
    }
    hash
}

/// Computes the maximum mean absolute difference across the 4×4 tiles (each 4×4 pixels = 16 samples)
/// of two 16×16 luma grids. Detects localized corner edits (e.g., Apple Pencil handwriting) while
/// ignoring low-amplitude JPEG recompression noise.
pub fn tile_max_delta(a: &[u8; 256], b: &[u8; 256]) -> u8 {
    let mut max_mean = 0u8;
    for ty in 0..4 {
        for tx in 0..4 {
            let mut sad = 0u32;
            for dy in 0..4 {
                let row_off = (ty * 4 + dy) * 16 + tx * 4;
                for dx in 0..4 {
                    sad += u32::from(a[row_off + dx].abs_diff(b[row_off + dx]));
                }
            }
            let mean = ((sad + 8) / 16).min(255) as u8;
            if mean > max_mean {
                max_mean = mean;
            }
        }
    }
    max_mean
}

/// Evaluates whether two frames are visually different using BOTH spatial dHash Hamming distance
/// (`>= CHANGE_THRESHOLD_BITS`) AND 4×4 tile max mean absolute difference (`>= TILE_CHANGE_THRESHOLD`).
///
/// Returns `(changed, effective_change_score, tile_max_delta)`.
pub fn frames_visually_changed(prev: &FrameSignature, curr: &FrameSignature) -> (bool, u32, u8) {
    let bits = hamming_distance(prev.dhash, curr.dhash);
    let tile_delta = match (prev.luma, curr.luma) {
        (Some(a), Some(b)) => tile_max_delta(&a, &b),
        _ => 0,
    };
    let changed = bits >= CHANGE_THRESHOLD_BITS || tile_delta >= TILE_CHANGE_THRESHOLD;
    let effective_score = if tile_delta >= TILE_CHANGE_THRESHOLD {
        bits.max(CHANGE_THRESHOLD_BITS)
    } else {
        bits
    };
    (changed, effective_score, tile_delta)
}

/// Computes a fast (<0.5ms) 64-bit spatial perceptual difference hash (dHash) via hardware
/// ImageIO luma downsampling (with pure-Rust fallback off macOS).
pub fn compute_perceptual_dhash(bytes: &[u8]) -> u64 {
    compute_frame_signature(bytes).dhash
}

pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

const DIVERSE_DHASH_MIN_BITS: u32 = 4;
const DIVERSE_OCR_MIN_JACCARD_DIST: f64 = 0.15;

fn ocr_token_set(text: Option<&str>) -> std::collections::HashSet<String> {
    let Some(raw) = text else {
        return std::collections::HashSet::new();
    };
    raw.split(|c: char| !c.is_alphanumeric())
        .filter_map(|tok| {
            let lower = tok.to_lowercase();
            (lower.chars().count() >= 2).then_some(lower)
        })
        .collect()
}

fn ocr_jaccard_distance(
    a: &std::collections::HashSet<String>,
    b: &std::collections::HashSet<String>,
) -> Option<f64> {
    if a.is_empty() && b.is_empty() {
        return None;
    }
    let intersection = a.intersection(b).count();
    let union = a.len() + b.len() - intersection;
    if union == 0 {
        return Some(0.0);
    }
    Some(1.0 - (intersection as f64 / union as f64))
}

/// Pairwise visual + OCR diversity distance in `[0.0, 1.0]` combining spatial 64-bit dHash
/// Hamming distance and Tier-0 OCR token Jaccard distance.
pub fn snapshot_diversity_distance(a: &CastSnapshot, b: &CastSnapshot) -> f64 {
    let tokens_a = ocr_token_set(a.ocr_text.as_deref());
    let tokens_b = ocr_token_set(b.ocr_text.as_deref());
    snapshot_pair_distance(a, &tokens_a, b, &tokens_b).0
}

fn snapshot_pair_distance(
    a: &CastSnapshot,
    tokens_a: &std::collections::HashSet<String>,
    b: &CastSnapshot,
    tokens_b: &std::collections::HashSet<String>,
) -> (f64, bool) {
    let dhash_bits = hamming_distance(a.dhash, b.dhash);
    let dhash_norm = (dhash_bits as f64) / 64.0;
    match ocr_jaccard_distance(tokens_a, tokens_b) {
        Some(ocr_dist) => {
            let combined = 0.60 * dhash_norm + 0.40 * ocr_dist;
            let distinct =
                dhash_bits >= DIVERSE_DHASH_MIN_BITS || ocr_dist >= DIVERSE_OCR_MIN_JACCARD_DIST;
            (combined, distinct)
        }
        None => {
            let distinct = if a.dhash == 0 && b.dhash == 0 {
                a.id != b.id
            } else {
                dhash_bits >= DIVERSE_DHASH_MIN_BITS
            };
            (dhash_norm, distinct)
        }
    }
}

/// Selects up to `max_count` (typically 10–12) maximally distinct keyframes across an entire
/// cast session using greedy max-min spatial dHash + OCR diversity, returned in chronological
/// (`seq` ascending) order.
pub fn select_diverse_snapshots(snapshots: &[CastSnapshot], max_count: usize) -> Vec<CastSnapshot> {
    if snapshots.is_empty() || max_count == 0 {
        return Vec::new();
    }
    if max_count == 1 {
        return vec![snapshots[snapshots.len() - 1].clone()];
    }

    let raw_tokens: Vec<std::collections::HashSet<String>> = snapshots
        .iter()
        .map(|s| ocr_token_set(s.ocr_text.as_deref()))
        .collect();

    // Pass 1: Collapse near-duplicate clusters (same slide + 1..3-bit JPEG jitter & same OCR),
    // keeping the sharpest representative (highest `change_score`, tie-break earliest `seq`).
    let mut reps: Vec<usize> = Vec::with_capacity(snapshots.len());
    for idx in 0..snapshots.len() {
        let dup_pos = reps.iter().position(|&rep_idx| {
            let (_, distinct) = snapshot_pair_distance(
                &snapshots[idx],
                &raw_tokens[idx],
                &snapshots[rep_idx],
                &raw_tokens[rep_idx],
            );
            !distinct
        });
        if let Some(pos) = dup_pos {
            let existing = reps[pos];
            if snapshots[idx].change_score > snapshots[existing].change_score {
                reps[pos] = idx;
            }
        } else {
            reps.push(idx);
        }
    }

    if reps.len() <= max_count {
        reps.sort_by_key(|&i| (snapshots[i].seq, i));
        return reps.into_iter().map(|i| snapshots[i].clone()).collect();
    }

    // Pass 2: Greedy max-min farthest-point sampling across distinct representatives,
    // anchoring the opening and closing slides of the session.
    let mut chosen_indices: Vec<usize> = Vec::with_capacity(max_count);
    let mut is_chosen = vec![false; reps.len()];

    chosen_indices.push(0);
    is_chosen[0] = true;

    let last = reps.len() - 1;
    if last > 0 && chosen_indices.len() < max_count {
        chosen_indices.push(last);
        is_chosen[last] = true;
    }

    while chosen_indices.len() < max_count {
        let mut best: Option<(usize, f64, u32)> = None;
        for pos in 0..reps.len() {
            if is_chosen[pos] {
                continue;
            }
            let cand_idx = reps[pos];
            let mut min_dist = f64::INFINITY;
            for &sel_pos in &chosen_indices {
                let sel_idx = reps[sel_pos];
                let (dist, _) = snapshot_pair_distance(
                    &snapshots[cand_idx],
                    &raw_tokens[cand_idx],
                    &snapshots[sel_idx],
                    &raw_tokens[sel_idx],
                );
                if dist < min_dist {
                    min_dist = dist;
                }
            }
            let score = snapshots[cand_idx].change_score;
            let is_better = match best {
                None => true,
                Some((_, best_dist, best_score)) => {
                    min_dist > best_dist + 1e-9
                        || ((min_dist - best_dist).abs() <= 1e-9 && score > best_score)
                }
            };
            if is_better {
                best = Some((pos, min_dist, score));
            }
        }
        let Some((pick, _, _)) = best else {
            break;
        };
        chosen_indices.push(pick);
        is_chosen[pick] = true;
    }

    // Restore chronological story order (seq ascending, tie-break by original index).
    let mut selected_snaps: Vec<usize> = chosen_indices.into_iter().map(|p| reps[p]).collect();
    selected_snaps.sort_by_key(|&i| (snapshots[i].seq, i));
    selected_snaps
        .into_iter()
        .map(|i| snapshots[i].clone())
        .collect()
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
    #[test]
    fn sweep_removes_only_files_outside_the_ring() {
        let dir = std::env::temp_dir().join(format!("didactum-sweep-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("cast-00001-keep.jpg");
        let orphan = dir.join("cast-00002-orphan.jpg");
        std::fs::write(&kept, b"k").unwrap();
        std::fs::write(&orphan, b"o").unwrap();
        assert_eq!(super::sweep_orphan_snapshots(&dir, std::slice::from_ref(&kept)), 1);
        assert!(kept.exists() && !orphan.exists());
    }

    use super::*;

    #[test]
    fn an_unloadable_tls_key_is_minted_again() {
        let dir = std::env::temp_dir().join(format!("didactum-tls-{}", uuid::Uuid::new_v4()));
        let mut attempts = 0;
        let (cert, key) = first_usable_identity(|| {
            attempts += 1;
            let (cert, mut key) = mint_tls_identity(&dir, "127.0.0.1")?;
            if attempts == 1 {
                key.pop();
            }
            Ok((cert, key))
        })
        .expect("a later mint loads");
        assert!(build_tls_acceptor(&cert, &key).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    fn minimal_jpeg() -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ]
    }

    async fn raw_http_get_bytes(port: u16, path: &str) -> (u16, Vec<u8>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.expect("write");
        let mut resp = Vec::new();
        let _ = timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
            .await
            .expect("read timeout");
        let sep = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("http header separator");
        let head = String::from_utf8_lossy(&resp[..sep]);
        let code = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .expect("status code");
        (code, resp[sep + 4..].to_vec())
    }

    async fn raw_http_get(port: u16, path: &str) -> (u16, String) {
        let (code, body) = raw_http_get_bytes(port, path).await;
        (code, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn stop_broadcasts_sse_stop_event_aborts_open_streams_and_resets_all_state() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-teardown-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        ));

        let status = receiver.start(Some(0)).await.expect("start cast");
        let port = status.port.expect("port");
        let pin = status.pin.clone().expect("pin");
        let loopback_port: u16 = status
            .loopback_base_url
            .as_deref()
            .and_then(|u| u.strip_prefix("http://127.0.0.1:"))
            .and_then(|p| p.parse().ok())
            .expect("loopback port");
        let stream_token = status.stream_token.clone().expect("stream token");

        // Ingest a frame so last_frame, last_frame_at, frame_seq, width, height, connected_device are set.
        receiver.ingest_decoded_frame("Chromebook 1", minimal_jpeg(), Some(640), Some(480));
        let pre_stop = receiver.status();
        assert_eq!(pre_stop.frame_seq, 1);
        assert!(pre_stop.last_frame_at.is_some());
        assert_eq!(pre_stop.width, Some(640));
        assert_eq!(pre_stop.height, Some(480));
        assert_eq!(pre_stop.connected_device.as_deref(), Some("Chromebook 1"));
        assert!(receiver.has_live_frame());
        assert!(receiver.latest_frame().is_some());

        // 1. Open active SSE client on /api/cast/events.
        let mut sse_stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect sse");
        let sse_req = format!(
            "GET /api/cast/events?pin={pin} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        );
        sse_stream.write_all(sse_req.as_bytes()).await.unwrap();
        let mut sse_buf = Vec::new();
        let mut tmp = [0u8; 2048];
        // Wait until initial `event: deck` arrives so the SSE stream is registered and live.
        timeout(Duration::from_secs(3), async {
            while !String::from_utf8_lossy(&sse_buf).contains("event: deck") {
                let n = sse_stream.read(&mut tmp).await.expect("read initial sse");
                assert!(n > 0, "unexpected EOF before initial deck event");
                sse_buf.extend_from_slice(&tmp[..n]);
            }
        })
        .await
        .expect("initial SSE deck event");

        // 2. Open active MJPEG client on loopback server.
        let mut mjpeg_stream = TcpStream::connect(("127.0.0.1", loopback_port))
            .await
            .expect("connect mjpeg");
        let mjpeg_req = format!(
            "GET /loopback/{stream_token}/stream.mjpeg HTTP/1.1\r\nHost: 127.0.0.1:{loopback_port}\r\n\r\n"
        );
        mjpeg_stream.write_all(mjpeg_req.as_bytes()).await.unwrap();
        let mut mjpeg_buf = Vec::new();
        timeout(Duration::from_secs(3), async {
            while !String::from_utf8_lossy(&mjpeg_buf).contains("--didactumframe") {
                let n = mjpeg_stream.read(&mut tmp).await.expect("read initial mjpeg");
                assert!(n > 0, "unexpected EOF before initial mjpeg part");
                mjpeg_buf.extend_from_slice(&tmp[..n]);
            }
        })
        .await
        .expect("initial MJPEG frame");

        // 3. Open an idle HTTP/1.1 Keep-Alive client.
        let mut keepalive_stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect keepalive");
        let ka_req = format!(
            "GET /api/cast/info HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n"
        );
        keepalive_stream.write_all(ka_req.as_bytes()).await.unwrap();
        let n = timeout(Duration::from_secs(2), keepalive_stream.read(&mut tmp))
            .await
            .expect("keepalive info")
            .expect("keepalive read");
        assert!(n > 0);

        // Now stop the receiver: SSE client MUST receive `event: stop` BEFORE disconnect,
        // and MJPEG + keep-alive connections MUST terminate promptly without hanging.
        let stopped = receiver.stop().await;

        // Read the remainder of the SSE stream to EOF.
        timeout(Duration::from_secs(2), sse_stream.read_to_end(&mut sse_buf))
            .await
            .expect("SSE stream must close promptly on stop()")
            .expect("read sse to EOF");
        let sse_text = String::from_utf8_lossy(&sse_buf);
        assert!(
            sse_text.contains("event: stop"),
            "SSE client must receive `event: stop` before socket close, got:\n{sse_text}"
        );
        assert!(
            sse_text.contains("\"reason\":\"stopped\""),
            "SSE stop event must carry reason=stopped, got:\n{sse_text}"
        );

        // MJPEG stream must reach EOF promptly.
        let mut mjpeg_rest = Vec::new();
        timeout(
            Duration::from_secs(2),
            mjpeg_stream.read_to_end(&mut mjpeg_rest),
        )
        .await
        .expect("MJPEG stream must close promptly on stop()")
        .expect("mjpeg EOF");

        // Idle keep-alive connection must reach EOF promptly.
        let mut ka_rest = Vec::new();
        timeout(
            Duration::from_secs(2),
            keepalive_stream.read_to_end(&mut ka_rest),
        )
        .await
        .expect("keep-alive connection must close promptly on stop()")
        .expect("keepalive EOF");

        // Total state reset assertions.
        assert!(!stopped.running);
        assert_eq!(stopped.frame_seq, 0);
        assert_eq!(stopped.last_frame_at, None);
        assert_eq!(stopped.width, None);
        assert_eq!(stopped.height, None);
        assert_eq!(stopped.connected_device, None);
        assert!(!receiver.has_live_frame());
        assert!(receiver.latest_frame().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_display_name_names_the_computer_within_one_bonjour_label() {
        assert_eq!(
            format_default_display_name(Some("  Maya’s MacBook\n")),
            "Didactum (Maya’s MacBook)"
        );
        assert_eq!(format_default_display_name(None), "Didactum Mac");
        assert_eq!(format_default_display_name(Some(" \t ")), "Didactum Mac");
        let long = format_default_display_name(Some(&"勉".repeat(40)));
        assert!(long.len() <= MAX_DISPLAY_NAME_BYTES, "{} bytes", long.len());
        assert!(long.starts_with("Didactum (勉") && long.ends_with("勉)"));
    }

    #[tokio::test]
    async fn dynamic_display_name_updates_status_info_dial_and_bonjour_specs() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-name-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        ));

        let unnamed = default_cast_display_name();
        assert_eq!(receiver.status().display_name, unnamed);
        assert_eq!(sanitize_display_name("   \n\t "), unnamed);
        let long = "Didactum ".to_string() + &"A".repeat(80);
        assert_eq!(sanitize_display_name(&long).chars().count(), 48);

        let started = receiver.start(Some(0)).await.expect("start");
        let port = started.port.expect("port");
        assert_eq!(started.display_name, unnamed);

        let updated = receiver.set_display_name("Didactum Sephira").await;
        assert_eq!(updated.display_name, "Didactum Sephira");

        // /api/cast/info exposes updated displayName.
        let (code, body) = raw_http_get(port, "/api/cast/info").await;
        assert_eq!(code, 200);
        let info: serde_json::Value = serde_json::from_str(&body).expect("info json");
        assert_eq!(info["displayName"], "Didactum Sephira");
        assert_eq!(info["name"], "Didactum Sephira");

        // DIAL /ssdp/device-desc.xml exposes updated <friendlyName> (and XML-escapes special chars).
        let (desc_code, desc_xml) = raw_http_get(port, "/ssdp/device-desc.xml").await;
        assert_eq!(desc_code, 200);
        assert!(desc_xml.contains("<friendlyName>Didactum Sephira</friendlyName>"));

        receiver.set_display_name("Didactum A&B <Lab>").await;
        let (_, escaped_xml) = raw_http_get(port, "/ssdp/device-desc.xml").await;
        assert!(escaped_xml.contains("<friendlyName>Didactum A&amp;B &lt;Lab&gt;</friendlyName>"));

        // Bonjour specs advertise the dynamic display name while keeping honest features=0x22.
        let specs = build_bonjour_registration_specs_for_display_name(
            "Didactum Sephira",
            DEFAULT_CAST_PORT,
            "AA:BB:CC:DD:EE:FF",
            AirPlayTrustPolicy::LanPeers,
        );
        assert_eq!(specs.len(), 2);
        let airplay = specs
            .iter()
            .find(|s| s.iter().any(|a| a == "_airplay._tcp"))
            .expect("_airplay._tcp");
        assert_eq!(airplay[1], "Didactum Sephira");
        assert!(airplay.iter().any(|a| a == "features=0x22"));
        let didactum = specs
            .iter()
            .find(|s| s.iter().any(|a| a == "_didactum-cast._tcp"))
            .expect("_didactum-cast._tcp");
        assert_eq!(didactum[1], "Didactum Sephira");

        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn default_port_binds_7788_and_falls_back_to_ephemeral_when_in_use() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-port-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let tls_dir = dir.join("cast_tls");
        std::fs::create_dir_all(&tls_dir).unwrap();

        // Bind default port first (avoids drop+rebind FD-inheritance races with parallel tests
        // that fork/exec child processes while a blocker socket is open).
        let primary = bind_lan_listener_with_env(None, None, &tls_dir)
            .await
            .expect("primary default port bind");
        let primary_port = primary.local_addr().unwrap().port();
        assert_ne!(primary_port, 0);

        if primary_port == DEFAULT_CAST_PORT {
            // While 7788 is held by `primary`, a second bind must fall back to an ephemeral port.
            let fallback = bind_lan_listener_with_env(None, None, &tls_dir)
                .await
                .expect("ephemeral fallback bind");
            let fallback_port = fallback.local_addr().unwrap().port();
            assert_ne!(fallback_port, 0);
            assert_ne!(
                fallback_port, DEFAULT_CAST_PORT,
                "must fall back to ephemeral port when 7788 is already bound"
            );
            drop(fallback);
        } else {
            // Only acceptable if an external process already occupies 7788 on this host.
            assert!(
                TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_CAST_PORT)))
                    .await
                    .is_err(),
                "expected default bind to pick {DEFAULT_CAST_PORT} when free, got {primary_port}"
            );
        }
        drop(primary);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn graceful_child_termination_sends_sigterm_before_sigkill() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-term-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("got-sigterm.txt");
        let ready = dir.join("ready.txt");

        // Child 1 traps SIGTERM, writes marker, and exits cleanly.
        // Background `sleep` + builtin `wait` ensures POSIX `/bin/sh` delivers the TERM trap
        // immediately instead of deferring it until a foreground `sleep` process exits.
        let script = format!(
            "trap 'kill \"$SPID\" 2>/dev/null || true; echo term > \"{}\"; exit 0' TERM; echo ok > \"{}\"; /bin/sleep 10 & SPID=$!; wait \"$SPID\"",
            marker.display(),
            ready.display()
        );
        let child_polite = tokio::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn polite child");

        // Wait briefly for trap to install.
        for _ in 0..40 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ready.exists(), "polite child trap failed to arm");

        // Child 2 ignores SIGTERM to test the 150ms fallback to SIGKILL (`exec` avoids orphan sleep).
        let child_stubborn = tokio::process::Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; exec /bin/sleep 10"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stubborn child");

        let started = Instant::now();
        terminate_children_gracefully(vec![child_polite, child_stubborn], DNSSD_SIGTERM_GRACE).await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "SIGKILL fallback must terminate stubborn child quickly"
        );
        assert!(
            marker.exists(),
            "polite child must receive SIGTERM before SIGKILL"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_decoded_frame_feeds_dhash_mjpeg_and_snapshots() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-decoded-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(16);
        let receiver = CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        );

        receiver.ingest_decoded_frame("AirPlay Mirroring", minimal_jpeg(), Some(1280), Some(720));
        let st = receiver.status();
        assert_eq!(st.frame_seq, 1);
        assert_eq!(st.width, Some(1280));
        assert_eq!(st.height, Some(720));
        assert_eq!(st.connected_device.as_deref(), Some("AirPlay Mirroring"));
        assert_eq!(st.snapshot_count, 1);
        assert!(receiver.latest_frame().is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn accept_webrtc_offer_and_stop_teardown_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-webrtc-wire-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        ));
        let st = receiver.start(Some(0)).await.unwrap();
        assert!(st.running);

        // Build a genuine str0m client SDP offer with H.264 video + control DataChannel.
        let mut cfg = str0m::Rtc::builder().clear_codecs();
        cfg.codec_config().add_h264(
            str0m::media::Pt::new_with_value(102),
            None,
            true,
            crate::cast_webrtc::H264_CONSTRAINED_BASELINE_PROFILE_ID,
        );
        let mut client = cfg.build(Instant::now());
        client.add_local_candidate(
            str0m::Candidate::host(
                "127.0.0.1:49152".parse().unwrap(),
                str0m::net::Protocol::Udp,
            )
            .unwrap(),
        );
        let mut change = client.sdp_api();
        change.add_media(
            str0m::media::MediaKind::Video,
            str0m::media::Direction::SendOnly,
            None,
            None,
            None,
        );
        change.add_channel(crate::cast_webrtc::CONTROL_CHANNEL_LABEL.to_string());
        let (offer, _pending) = change.apply().unwrap();

        let answer_sdp = receiver
            .accept_webrtc_offer(&offer.to_sdp_string(), "Sephira Chromebook")
            .await
            .expect("accept_webrtc_offer must return valid SDP answer");
        assert!(answer_sdp.contains("m=video"), "answer must include video m-line");
        assert!(answer_sdp.contains("H264"), "answer must negotiate H.264");
        assert!(
            receiver.active_webrtc.lock().await.is_some(),
            "active WebRTC session must be tracked"
        );

        let stopped = receiver.stop().await;
        assert!(!stopped.running);
        assert!(
            receiver.active_webrtc.lock().await.is_none(),
            "stop() must tear down and clear active WebRTC session"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_airplay_bridge_binary_checks_env_override_then_exe_sibling() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-binfind-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let exe_dir = dir.join("MacOS");
        let override_dir = dir.join("override");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&override_dir).unwrap();

        let fake_exe = exe_dir.join("Didactum");
        std::fs::write(&fake_exe, b"exe").unwrap();

        // Neither env override nor sibling exists -> None.
        assert_eq!(
            find_airplay_bridge_binary_with(None, Some(&fake_exe)),
            None
        );

        // Sibling binary beside current_exe -> found.
        let sibling = exe_dir.join(AIRPLAY_BRIDGE_BINARY_NAME);
        std::fs::write(&sibling, b"sibling").unwrap();
        assert_eq!(
            find_airplay_bridge_binary_with(None, Some(&fake_exe)),
            Some(sibling.clone())
        );

        // Non-existent env override falls back to sibling.
        let missing = override_dir.join("does-not-exist");
        assert_eq!(
            find_airplay_bridge_binary_with(missing.to_str(), Some(&fake_exe)),
            Some(sibling)
        );

        // Existing env override takes priority over sibling.
        let override_bin = override_dir.join("custom-airplay-bridge");
        std::fs::write(&override_bin, b"override").unwrap();
        assert_eq!(
            find_airplay_bridge_binary_with(override_bin.to_str(), Some(&fake_exe)),
            Some(override_bin)
        );

        // Duplicate Bonjour suppression: when sidecar owns AirPlay, advertise_airplay=false
        // must omit _airplay._tcp and only register _didactum-cast._tcp.
        let specs_no_ap = build_bonjour_registration_specs_with_airplay(
            "Didactum Sephira",
            DEFAULT_CAST_PORT,
            "AA:BB:CC:DD:EE:FF",
            AirPlayTrustPolicy::LanPeers,
            false,
        );
        assert_eq!(specs_no_ap.len(), 1);
        assert!(specs_no_ap[0].iter().any(|a| a == "_didactum-cast._tcp"));
        assert!(!specs_no_ap[0].iter().any(|a| a == "_airplay._tcp"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn airplay_bridge_sidecar_lifecycle_spawns_restarts_on_rename_and_sigterms_before_socket_stop() {
        use std::os::unix::fs::PermissionsExt;

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/dact-sc-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("sidecar.log");
        let mock_bin = dir.join("didactum-airplay-bridge");

        // Mock sidecar executable that records argv, waits until SIGTERM, checks whether the
        // Unix socket is still alive at SIGTERM time, and exits 0 cleanly.
        let script = format!(
            "#!/bin/sh\n\
             NAME=\"\"\n\
             SOCK=\"\"\n\
             HW=\"\"\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --name) NAME=\"$2\"; shift 2 ;;\n\
                 --socket) SOCK=\"$2\"; shift 2 ;;\n\
                 --hwaddr) HW=\"$2\"; shift 2 ;;\n\
                 *) shift ;;\n\
               esac\n\
             done\n\
             on_term() {{\n\
               kill \"$SPID\" 2>/dev/null || true\n\
               if [ -S \"$SOCK\" ]; then\n\
                 echo \"SIGTERM|$NAME|SOCK_ALIVE\" >> \"{log}\"\n\
               else\n\
                 echo \"SIGTERM|$NAME|SOCK_GONE\" >> \"{log}\"\n\
               fi\n\
               exit 0\n\
             }}\n\
             trap on_term TERM\n\
             echo \"START|$NAME|$SOCK|$HW\" >> \"{log}\"\n\
             /bin/sleep 30 & SPID=$!\n\
             wait \"$SPID\"\n",
            log = log_path.display()
        );
        std::fs::write(&mock_bin, script).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, _rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));
        receiver
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .airplay_bridge_bin_override = Some(mock_bin);

        let expected_sock = dir.join(crate::airplay_bridge::AIRPLAY_BRIDGE_SOCKET_NAME);
        let status = receiver.start(Some(0)).await.expect("start cast receiver");
        assert!(status.running);
        assert!(status.airplay_ready);

        // Wait for first sidecar launch line.
        let mut log_text = String::new();
        for _ in 0..60 {
            log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
            if log_text.contains("START|Didactum") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let initial = default_cast_display_name();
        assert!(
            log_text.contains(&format!("START|{initial}|{}|", expected_sock.display())),
            "sidecar must spawn with initial display name and socket path, got:\n{log_text}"
        );

        // Renaming display name while running must SIGTERM old sidecar and respawn with new name.
        receiver.set_display_name("Didactum Sephira").await;
        for _ in 0..60 {
            log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
            if log_text.contains("START|Didactum Sephira|") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            log_text.contains(&format!("SIGTERM|{initial}|SOCK_ALIVE")),
            "rename must SIGTERM first sidecar cleanly while socket is live, got:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!(
                "START|Didactum Sephira|{}|",
                expected_sock.display()
            )),
            "rename must respawn sidecar with new display name, got:\n{log_text}"
        );

        // Stopping receiver must SIGTERM sidecar BEFORE removing airplay-ingest.sock.
        let stopped = receiver.stop().await;
        assert!(!stopped.running);
        assert!(!expected_sock.exists(), "airplay-ingest.sock must be removed on stop()");

        let final_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            final_log.contains("SIGTERM|Didactum Sephira|SOCK_ALIVE"),
            "stop() must SIGTERM sidecar BEFORE stopping airplay-ingest.sock, got:\n{final_log}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn loopback_frame_jpg_serves_latest_frame_and_sender_disconnect_resets_state() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-frame-jpg-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, mut rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        ));

        let st = receiver.start(Some(0)).await.expect("start cast");
        let loopback_port: u16 = st
            .loopback_base_url
            .as_deref()
            .and_then(|u| u.strip_prefix("http://127.0.0.1:"))
            .and_then(|p| p.parse().ok())
            .expect("loopback port");
        let token = st.stream_token.clone().expect("stream token");

        // Before any frame arrives, frame.jpg returns 404 and sight_snapshots_for_turn returns None.
        let (code_empty, _) = raw_http_get(loopback_port, &format!("/loopback/{token}/frame.jpg")).await;
        assert_eq!(code_empty, 404);
        assert!(receiver.sight_snapshots_for_turn(false).is_none());

        // Ingest a frame -> frame.jpg returns 200 with exact JPEG bytes and sight_snapshots_for_turn returns Some.
        let jpeg = minimal_jpeg();
        receiver.ingest_decoded_frame("Sephira iPad", jpeg.clone(), Some(640), Some(480));
        let (code_ok, body_ok) =
            raw_http_get_bytes(loopback_port, &format!("/loopback/{token}/frame.jpg?seq=1")).await;
        assert_eq!(code_ok, 200);
        assert_eq!(body_ok, jpeg);
        assert!(receiver.sight_snapshots_for_turn(false).is_some());

        // Sender disconnects -> connected_device, last_frame, frame_seq all reset, live_frame_tx cleared,
        // frame.jpg returns 404, sight_snapshots_for_turn returns None, and CastStatus event emitted.
        while rx.try_recv().is_ok() {}
        receiver.handle_sender_disconnected();

        let after = receiver.status();
        assert!(after.running, "receiver stays running waiting for next sender");
        assert_eq!(after.connected_device, None);
        assert_eq!(after.frame_seq, 0);
        assert_eq!(after.last_frame_at, None);
        assert!(!receiver.has_live_frame());
        assert!(receiver.latest_frame().is_none());
        assert!(receiver.sight_snapshots_for_turn(false).is_none());

        let (code_after, _) =
            raw_http_get(loopback_port, &format!("/loopback/{token}/frame.jpg?seq=2")).await;
        assert_eq!(code_after, 404);

        let emitted = rx.try_recv().expect("must emit CastStatus on sender disconnect");
        match emitted {
            AppEvent::CastStatus(ev) => {
                assert_eq!(ev.connected_device, None);
                assert_eq!(ev.frame_seq, 0);
            }
            other => panic!("expected CastStatus event, got {other:?}"),
        }

        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dual_stack_cast_listener_accepts_ipv4_and_ipv6_and_bonjour_includes_ip() {
        let listener = bind_dual_stack_or_v4(0)
            .await
            .expect("bind dual-stack or v4 listener");
        let port = listener.local_addr().expect("local_addr").port();
        let is_v6 = listener.local_addr().unwrap().is_ipv6();

        let accept_task = tokio::spawn(async move {
            let _ = listener.accept().await;
            if is_v6 {
                let _ = listener.accept().await;
            }
        });

        let v4_conn = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
        assert!(v4_conn.is_ok(), "IPv4 client must connect to cast listener");
        drop(v4_conn);

        if is_v6 {
            let v6_conn = tokio::net::TcpStream::connect(("::1", port)).await;
            assert!(v6_conn.is_ok(), "IPv6 client must connect to dual-stack cast listener");
            drop(v6_conn);
        }
        let _ = accept_task.await;

        let sample_ip = Ipv4Addr::new(192, 168, 1, 42).to_string();
        let specs = build_bonjour_registration_specs_with_airplay_and_ip(
            "Didactum",
            7788,
            "11:22:33:44:55:66",
            AirPlayTrustPolicy::LanPeers,
            false,
            Some(&sample_ip),
        );
        assert_eq!(specs.len(), 1);
        assert!(specs[0].iter().any(|a| a == &format!("ip={sample_ip}")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn airplay_sidecar_recovers_from_transient_crash_and_falls_back_to_photo_bonjour() {
        use std::os::unix::fs::PermissionsExt;

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/dact-heal-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mode_file = dir.join("sidecar-mode");
        let pid_file = dir.join("sidecar-pid");
        let log_file = dir.join("sidecar.log");
        let dnssd_log = dir.join("dnssd.log");
        std::fs::write(&mode_file, "stay").unwrap();

        let mock_sidecar = dir.join("didactum-airplay-bridge");
        let sidecar_script = format!(
            "#!/bin/sh\n\
             STDIN_KIND=\"OTHER\"\n\
             if [ -p /dev/stdin ]; then STDIN_KIND=\"PIPE\"; fi\n\
             MODE=$(cat \"{mode}\" 2>/dev/null || echo stay)\n\
             echo \"LAUNCH|$$|$MODE|$STDIN_KIND\" >> \"{log}\"\n\
             if [ \"$MODE\" = \"crash\" ]; then exit 1; fi\n\
             echo \"$$\" > \"{pid}\"\n\
             trap 'kill \"$SPID\" 2>/dev/null || true; exit 0' TERM\n\
             /bin/sleep 30 & SPID=$!\n\
             wait \"$SPID\"\n",
            mode = mode_file.display(),
            log = log_file.display(),
            pid = pid_file.display(),
        );
        std::fs::write(&mock_sidecar, sidecar_script).unwrap();
        std::fs::set_permissions(&mock_sidecar, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mock_dnssd = dir.join("mock-dns-sd");
        let dnssd_script = format!(
            "#!/bin/sh\n\
             echo \"DNSSD|$*\" >> \"{log}\"\n\
             trap 'kill \"$SPID\" 2>/dev/null || true; exit 0' TERM\n\
             /bin/sleep 30 & SPID=$!\n\
             wait \"$SPID\"\n",
            log = dnssd_log.display(),
        );
        std::fs::write(&mock_dnssd, dnssd_script).unwrap();
        std::fs::set_permissions(&mock_dnssd, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));
        {
            let mut guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.airplay_bridge_bin_override = Some(mock_sidecar);
            guard.dnssd_bin_override = Some(mock_dnssd);
        }

        let status = receiver.start(Some(0)).await.expect("start cast");
        assert!(status.airplay_ready);

        // Wait for sidecar #1 PID & verify piped stdin.
        let mut pid1 = String::new();
        for _ in 0..50 {
            pid1 = std::fs::read_to_string(&pid_file).unwrap_or_default().trim().to_string();
            if !pid1.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!pid1.is_empty(), "sidecar #1 must write PID");
        let first_log = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            first_log.contains("PIPE"),
            "sidecar must be spawned with piped stdin handle, got:\n{first_log}"
        );

        // Drain initial CastStatus event, then kill sidecar #1 (simulate crash).
        while rx.try_recv().is_ok() {}
        let _ = tokio::process::Command::new("/bin/kill")
            .args(["-KILL", &pid1])
            .status()
            .await;

        // Within <=5s, monitor must detect crash (airplay_ready=false) and recover sidecar #2 (airplay_ready=true).
        let mut saw_false = false;
        let mut recovered_true = false;
        let mut pid2 = String::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            while let Ok(ev) = rx.try_recv() {
                if let AppEvent::CastStatus(st) = ev {
                    if !st.airplay_ready {
                        saw_false = true;
                    } else if saw_false {
                        recovered_true = true;
                    }
                }
            }
            pid2 = std::fs::read_to_string(&pid_file).unwrap_or_default().trim().to_string();
            if saw_false && recovered_true && !pid2.is_empty() && pid2 != pid1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(saw_false, "must emit CastStatus(airplay_ready=false) on sidecar crash");
        assert!(recovered_true, "must emit CastStatus(airplay_ready=true) after sidecar recovery");
        assert!(!pid2.is_empty() && pid2 != pid1, "must respawn a new sidecar process");

        // Now force sidecar crashes past the restart bound and verify fallback to AirPlay Photo Bonjour.
        while rx.try_recv().is_ok() {}
        std::fs::write(&mode_file, "crash").unwrap();
        let _ = tokio::process::Command::new("/bin/kill")
            .args(["-KILL", &pid2])
            .status()
            .await;

        let mut fell_back_to_bonjour = false;
        let fallback_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < fallback_deadline {
            let dlog = std::fs::read_to_string(&dnssd_log).unwrap_or_default();
            if dlog.contains("_airplay._tcp") && receiver.status().airplay_ready {
                fell_back_to_bonjour = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            fell_back_to_bonjour,
            "exhausting sidecar restarts must fall back to AirPlay Photo Bonjour within 5s; dnssd_log:\n{}",
            std::fs::read_to_string(&dnssd_log).unwrap_or_default()
        );

        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dnssd_crash_exhaustion_reports_honest_airplay_ready_false() {
        use std::os::unix::fs::PermissionsExt;

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/dact-dnssd-fail-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mode_file = dir.join("dnssd-mode");
        let pid_file = dir.join("dnssd-airplay.pid");
        std::fs::write(&mode_file, "stay").unwrap();

        // Point sidecar override to a missing path so AirPlay uses Photo Bonjour (dns-sd) directly.
        let missing_sidecar = dir.join("missing-sidecar");
        let mock_dnssd = dir.join("mock-dns-sd");
        let dnssd_script = format!(
            "#!/bin/sh\n\
             MODE=$(cat \"{mode}\" 2>/dev/null || echo stay)\n\
             if [ \"$MODE\" = \"crash\" ]; then exit 1; fi\n\
             case \"$*\" in\n\
               *_airplay._tcp*) echo \"$$\" > \"{pid}\" ;;\n\
             esac\n\
             trap 'kill \"$SPID\" 2>/dev/null || true; exit 0' TERM\n\
             /bin/sleep 30 & SPID=$!\n\
             wait \"$SPID\"\n",
            mode = mode_file.display(),
            pid = pid_file.display(),
        );
        std::fs::write(&mock_dnssd, dnssd_script).unwrap();
        std::fs::set_permissions(&mock_dnssd, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));
        {
            let mut guard = receiver.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.airplay_bridge_bin_override = Some(missing_sidecar);
            guard.dnssd_bin_override = Some(mock_dnssd);
        }

        let status = receiver.start(Some(0)).await.expect("start cast");
        assert!(status.airplay_ready);

        let mut pid = String::new();
        for _ in 0..50 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default().trim().to_string();
            if !pid.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!pid.is_empty(), "mock airplay dns-sd must write PID");

        while rx.try_recv().is_ok() {}
        std::fs::write(&mode_file, "crash").unwrap();
        let _ = tokio::process::Command::new("/bin/kill")
            .args(["-KILL", &pid])
            .status()
            .await;

        // The timeout only stops a hang: how fast the restarts run out is not the guarantee.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match rx.recv().await {
                    Ok(AppEvent::CastStatus(st)) if !st.airplay_ready => break,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => panic!("cast events closed"),
                }
            }
        })
        .await
        .expect("a dead dns-sd must emit CastStatus(airplay_ready=false)");

        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn http_and_loopback_servers_enforce_connection_semaphore_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert_eq!(MAX_CONNECTIONS, 128);
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-sem-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("cast_snapshots"),
            dir.join("cast_tls"),
            tx,
        ));

        // 1. Cap HTTP server at 2 concurrent connections.
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = http_listener.local_addr().unwrap().port();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_sse_tx, sse_rx) = watch::channel(false);
        let http_tasks = Arc::new(ConnectionTaskRegistry::new());
        let http_task = tokio::spawn(run_http_server_with_limit(
            http_listener,
            Arc::clone(&receiver),
            shutdown_rx.clone(),
            sse_rx,
            Arc::clone(&http_tasks),
            Arc::new(AtomicUsize::new(0)),
            2,
        ));

        let h1 = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
        let h2 = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        let mut h3 = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
        h3.write_all(b"GET /api/cast/info HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut rejected_buf = Vec::new();
        let _ = timeout(Duration::from_secs(1), h3.read_to_end(&mut rejected_buf))
            .await
            .expect("capped HTTP connection must close promptly");
        assert!(
            rejected_buf.is_empty(),
            "3rd HTTP connection past Semaphore limit must be dropped, got: {}",
            String::from_utf8_lossy(&rejected_buf)
        );

        drop(h1);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let (code, _) = raw_http_get(http_port, "/api/cast/info").await;
        assert_eq!(code, 200);
        drop(h2);

        // 2. Cap Loopback server at 2 concurrent connections.
        let lb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lb_port = lb_listener.local_addr().unwrap().port();
        let lb_tasks = Arc::new(ConnectionTaskRegistry::new());
        let lb_task = tokio::spawn(run_loopback_server_with_limit(
            lb_listener,
            lb_port,
            Arc::clone(&receiver),
            shutdown_rx,
            Arc::clone(&lb_tasks),
            2,
        ));

        let l1 = TcpStream::connect(("127.0.0.1", lb_port)).await.unwrap();
        let l2 = TcpStream::connect(("127.0.0.1", lb_port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        let mut l3 = TcpStream::connect(("127.0.0.1", lb_port)).await.unwrap();
        let req = format!(
            "GET /loopback/tok/frame.jpg HTTP/1.1\r\nHost: 127.0.0.1:{lb_port}\r\nConnection: close\r\n\r\n"
        );
        l3.write_all(req.as_bytes()).await.unwrap();
        let mut lb_rejected = Vec::new();
        let _ = timeout(Duration::from_secs(1), l3.read_to_end(&mut lb_rejected))
            .await
            .expect("capped loopback connection must close promptly");
        assert!(
            lb_rejected.is_empty(),
            "3rd loopback connection past Semaphore limit must be dropped, got: {}",
            String::from_utf8_lossy(&lb_rejected)
        );

        drop(l1);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let (lb_code, _) = raw_http_get(lb_port, "/loopback/tok/frame.jpg").await;
        assert_eq!(lb_code, 401);
        drop(l2);

        let _ = shutdown_tx.send(true);
        let _ = http_task.await;
        let _ = lb_task.await;
        http_tasks.abort_all_and_drain().await;
        lb_tasks.abort_all_and_drain().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn async_ingest_capture_get_clear_and_generation_guard() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-async-io-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let snap_dir = dir.join("cast_snapshots");
        std::fs::create_dir_all(&snap_dir).unwrap();
        let orphan = snap_dir.join("orphan-leftover.jpg");
        std::fs::write(&orphan, b"stale").unwrap();

        let (tx, _rx) = broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            snap_dir.clone(),
            dir.join("cast_tls"),
            tx,
        ));

        let st = receiver.start(Some(0)).await.expect("start cast");
        assert!(!orphan.exists(), "start() must sweep orphan snapshots off-lock");

        let jpeg = minimal_jpeg();
        let ev = receiver
            .ingest_frame_async("Chromebook", Some("image/jpeg"), jpeg.clone())
            .await
            .expect("ingest_frame_async");
        assert!(ev.captured_new_snapshot);
        assert_eq!(ev.captured_count, 1);

        let forced = receiver.capture_now_async().await.expect("capture_now_async");
        let (fetched, bytes) = receiver
            .get_snapshot_async(&forced.id)
            .await
            .expect("get_snapshot_async");
        assert_eq!(fetched.id, forced.id);
        assert_eq!(bytes, jpeg);

        let loopback_port: u16 = st
            .loopback_base_url
            .as_deref()
            .and_then(|u| u.strip_prefix("http://127.0.0.1:"))
            .and_then(|p| p.parse().ok())
            .expect("loopback port");
        let token = st.stream_token.clone().expect("stream token");
        let (lb_code, lb_bytes) = raw_http_get_bytes(
            loopback_port,
            &format!("/loopback/{token}/snap/{}", forced.id),
        )
        .await;
        assert_eq!(lb_code, 200);
        assert_eq!(lb_bytes, jpeg);

        // Stale write prepared before clear_snapshots_async must not leak into cleared ring.
        let (pending, s_score, s_tile) = receiver.prepare_capture_now_locked().unwrap();
        let cleared = receiver.clear_snapshots_async().await;
        assert_eq!(cleared.snapshot_count, 0);
        write_snapshot_file(&pending).unwrap();
        let stale_path = receiver
            .commit_capture_now_locked(pending, s_score, s_tile)
            .expect_err("stale generation write must be rejected after clear_snapshots_async");
        remove_snapshot_files(vec![stale_path]);
        assert!(receiver.list_snapshots().is_empty());

        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
