//! Runs `dade-server` (or connects to a model server already running) and reports its state.

use std::collections::VecDeque;
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::time::timeout_at;

use ::http::Method;
use protocol::brand::MARK;
use protocol::constants::local_engine_defaults;
use protocol::{HardwareProfile, LocalEngineStatus};
use rand::RngCore;

use crate::cleanup::{self, model_ids_match, ModelCleanupReport};
use crate::catalog::{family_label, model_family, model_short_name, scan_models_dir, validate_model_dir};
use crate::discover::{
    self, discover_external_server, probe_candidates, DiscoveredServer, DiscoveryCandidate,
};
use crate::download::{self, download_in_progress, AdminOutcome, Stop};
use crate::engine::{
    DadeEngine, DetectedBinary, EngineKind, HealthProbe, LaunchConfig, LocalEngine,
};
use crate::engine_routing::check_dade_contract;
use crate::engine_update;
use crate::error::{LocalEngineError, Result};
use crate::hardware::{free_disk_bytes, probe_hardware};
use crate::http::{self, Server};
pub use crate::http::RetryPolicy;
use crate::panel::{self, PANEL_MODEL};
use crate::process::ManagedProcess;
use crate::progress::{emit, emit_error, emit_stopped, ProgressSink};
use crate::recommend::Pace;

mod on_device;
mod transfers;

use on_device::{engine_name, Detached};
use transfers::{Claim, DeleteHold, SharedTransfers};

/// A server fault, reported to the observer set with [`LocalEngineSupervisor::set_fault_observer`].
/// Numbers and kinds only: never log text, paths or prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalEngineFault {
    /// The managed server exited by itself.
    CrashExit {
        exit_code: Option<i32>,
        signal: Option<i32>,
        uptime_s: Option<u64>,
        /// It was running in safe mode.
        safe_mode: bool,
    },
    /// The graphics chip stopped answering the managed server, which was then stopped.
    GpuHang { uptime_s: Option<u64>, safe_mode: bool },
    StartupTimeout,
    /// HTTP 507 loading a model: not enough memory.
    Oom507,
    /// The server refused the API key.
    Auth401,
    /// Any other error status from the server.
    Http(u16),
    /// The self-heal loop restarted a managed server that had crashed; `attempt` counts
    /// restarts within the current [`HealPolicy::window`].
    SelfHealed { attempt: u32 },
    /// The server crashed again after `restarts` automatic restarts within the window, so
    /// self-healing stopped until the window frees up or the user starts it.
    HealCircuitOpen { restarts: u32 },
}

/// The shell that runs the engine reports a signal's death as this plus the signal.
const SIGNAL_EXIT_BASE: i32 = 128;
/// Two crashes this close together, and the engine is not restarted as it was.
const CRASH_PAIR_WINDOW: Duration = Duration::from_secs(60);

pub type FaultObserver = Arc<dyn Fn(LocalEngineFault) + Send + Sync>;

/// When the self-heal loop may restart a crashed managed server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealPolicy {
    /// Automatic restarts allowed within `window`; one more crash opens the circuit.
    pub max_restarts: usize,
    pub window: Duration,
    /// Wait before restart 1, 2, 3, ...; the last entry repeats.
    pub backoff: Vec<Duration>,
}

impl Default for HealPolicy {
    /// 3 restarts per 10 minutes, waiting 2 s, 5 s, then 15 s.
    fn default() -> Self {
        Self {
            max_restarts: 3,
            window: Duration::from_secs(10 * 60),
            backoff: [2, 5, 15].map(Duration::from_secs).to_vec(),
        }
    }
}

/// What [`LocalEngineSupervisor::heal_if_crashed`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealOutcome {
    /// The server is running (or was started meanwhile by someone else).
    Healthy,
    /// Nothing to heal: no managed server was ever started here, or a discovered one is in use.
    NotManaged,
    /// The user stopped the server; it stays stopped.
    UserStopped,
    /// Strict Offline Mode keeps the loop off a non-loopback external server.
    Offline,
    /// The configured external server answered again and is attached.
    Reattached,
    /// The crashed managed server was restarted and answers.
    Healed { attempt: u32 },
    /// Too many restarts within the window: not restarting for now.
    CircuitOpen,
    Failed(String),
}

/// Cancel signal for an in-flight crash-backoff sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffCancel {
    /// External server attached, model switched, or explicit start/stop: abort pending sleep.
    Abort,
    /// Turn recovery (`recover()`) needs the server right now: wake pending sleep and launch.
    Expedite,
}

struct BackoffControl {
    cancel_tx: tokio::sync::watch::Sender<Option<BackoffCancel>>,
    done_tx: tokio::sync::watch::Sender<bool>,
}

impl std::fmt::Debug for BackoffControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackoffControl")
            .field("cancel", &*self.cancel_tx.borrow())
            .field("done", &*self.done_tx.borrow())
            .finish()
    }
}

impl BackoffControl {
    fn new() -> Self {
        let (cancel_tx, _) = tokio::sync::watch::channel(None);
        let (done_tx, _) = tokio::sync::watch::channel(false);
        Self { cancel_tx, done_tx }
    }

    fn signal(&self, kind: BackoffCancel) {
        self.cancel_tx.send_modify(|current| {
            // Abort takes precedence over Expedite if both race.
            if *current != Some(BackoffCancel::Abort) {
                *current = Some(kind);
            }
        });
    }

    fn cancel_reason(&self) -> Option<BackoffCancel> {
        *self.cancel_tx.borrow()
    }

    async fn wait_wake(&self) -> BackoffCancel {
        let mut rx = self.cancel_tx.subscribe();
        let reason = match rx.wait_for(|v| v.is_some()).await {
            Ok(v) => v.unwrap_or(BackoffCancel::Abort),
            Err(_) => BackoffCancel::Abort,
        };
        reason
    }

    fn mark_done(&self) {
        // `done_tx` drops its initial receiver in `new()`, so use `send_replace` so
        // callers invoking `wait_done()` after completion never wedge.
        self.done_tx.send_replace(true);
    }

    async fn wait_done(&self) {
        let mut rx = self.done_tx.subscribe();
        let _ = rx.wait_for(|&done| done).await;
    }
}

#[derive(Debug, Clone)]
struct PendingBackoff {
    id: u64,
    generation: u64,
    control: Arc<BackoffControl>,
}

struct BackoffGuard<'a> {
    heal: &'a Mutex<HealTracker>,
    id: u64,
    control: Arc<BackoffControl>,
}

impl Drop for BackoffGuard<'_> {
    fn drop(&mut self) {
        let mut tracker = self.heal.lock().unwrap_or_else(PoisonError::into_inner);
        if tracker.backoff.as_ref().is_some_and(|b| b.id == self.id) {
            tracker.backoff = None;
        }
        drop(tracker);
        self.control.mark_done();
    }
}

/// Recent automatic restarts, for the circuit breaker.
#[derive(Debug, Default)]
struct HealTracker {
    recent: VecDeque<Instant>,
    /// The open circuit was already reported, so it is reported once per opening.
    open_reported: bool,
    next_backoff_id: u64,
    backoff: Option<PendingBackoff>,
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Restart { attempt: u32, delay: Duration },
    Open { newly: bool, restarts: u32 },
}

impl HealTracker {
    /// Admit and record a restart at `now`, or refuse it while the window is full.
    fn admit(&mut self, now: Instant, policy: &HealPolicy) -> Admission {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= policy.window)
        {
            self.recent.pop_front();
        }
        let count = self.recent.len();
        let restarts = u32::try_from(count).unwrap_or(u32::MAX);
        if count >= policy.max_restarts {
            let newly = !self.open_reported;
            self.open_reported = true;
            return Admission::Open { newly, restarts };
        }
        self.open_reported = false;
        self.recent.push_back(now);
        let delay = policy
            .backoff
            .get(count)
            .or(policy.backoff.last())
            .copied()
            .unwrap_or_default();
        Admission::Restart {
            attempt: restarts.saturating_add(1),
            delay,
        }
    }
}

/// How long [`LocalEngineSupervisor::await_ready`] waits on a server it does not run that refuses
/// connections.
const EXTERNAL_GRACE: Duration = Duration::from_secs(5);
/// Lines kept in [`LogRing`].
pub const LOG_RING_LINES: usize = 30;
/// A raw line is cut here before it is kept; the diagnostics scrubber cuts further.
const LOG_LINE_MAX_CHARS: usize = 1000;
/// How much of the engine log tail is read when a fault is noticed.
const LOG_TAIL_BYTES: usize = 16 * 1024;

/// The newest [`LOG_RING_LINES`] lines of engine output and supervisor lifecycle notes, for a
/// crash report. Raw: the keys this supervisor minted are masked, but everything else must go
/// through the diagnostics scrubber before it leaves the process.
#[derive(Debug, Default)]
pub struct LogRing {
    lines: Mutex<VecDeque<String>>,
}

impl LogRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keep each non-blank line of `text`, evicting the oldest beyond the cap.
    pub fn push(&self, text: &str) {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        for line in text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()) {
            if lines.len() == LOG_RING_LINES {
                lines.pop_front();
            }
            lines.push_back(mask_minted_keys(&line.chars().take(LOG_LINE_MAX_CHARS).collect::<String>()));
        }
    }

    /// Oldest first.
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Like [`Self::snapshot`], but never blocks: for a panic hook, which may run on a thread
    /// that already holds the lock. Empty when the lock is taken.
    pub fn try_snapshot(&self) -> Vec<String> {
        match self.lines.try_lock() {
            Ok(lines) => lines.iter().cloned().collect(),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().iter().cloned().collect(),
            Err(std::sync::TryLockError::WouldBlock) => Vec::new(),
        }
    }
}

/// Replace every key this supervisor could have minted (`didactum-` + 32 hex) with a marker.
fn mask_minted_keys(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(KEY_PREFIX) {
        let after = &rest[at + KEY_PREFIX.len()..];
        let hex = after.bytes().take_while(u8::is_ascii_hexdigit).count();
        out.push_str(&rest[..at]);
        if hex >= 16 {
            out.push_str("<api-key>");
            rest = &after[hex..];
        } else {
            out.push_str(KEY_PREFIX);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The last `max_lines` lines of `path`, reading at most [`LOG_TAIL_BYTES`] from its end.
fn read_log_tail(path: &Path, max_lines: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES as u64);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    // A tail that starts mid-line starts with a fragment.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let lines: Vec<String> = lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    lines[lines.len().saturating_sub(max_lines)..].to_vec()
}

/// Marks keys this supervisor minted, so only those are ever scrubbed from disk.
const KEY_PREFIX: &str = "didactum-";
const KEY_REJECTED: &str = "The on-device engine rejected the API key";
/// What to do about it when the server is someone else's.
pub const SERVER_KEY_REJECTED: &str = "The connected server rejected the API key. Enter the key it expects in Settings \u{2192} On-Device AI \u{2192} API key.";
/// How long the self-heal loop waits for `/health`.
const WATCHDOG_DEADLINE: Duration = Duration::from_secs(3);
/// The longest one health refresh may take, every step included.
const PROBE_DEADLINE: Duration = Duration::from_secs(8);
/// Longest a startup probe stands in for new ones when no warm-up ends the window first.
const STARTUP_WINDOW: Duration = Duration::from_secs(15);
const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
#[derive(Clone)]
pub struct LocalEngineConfig {
    /// Didactum's engine folder: logs, the panel and any engine installed there.
    pub base_dir: PathBuf,
    pub models_dir: PathBuf,
    pub host: String,
    /// Preferred port. If it is taken (or 0) a free one is chosen.
    pub port: u16,
    pub offline_mode: bool,
    /// Launch this `dade-server` instead of searching for one.
    pub binary_override: Option<PathBuf>,
    /// Use this already-running model server instead of launching one.
    pub external_base_url: Option<String>,
    pub external_api_key: Option<String>,
    /// Human-readable description of where `external_base_url` came from
    /// (e.g. `"local model router (127.0.0.1:8094)"`).
    pub external_source: Option<String>,
    /// Allow `refresh_health` to dynamically discover a running local model server
    /// started after Didactum launched. Defaults to `false` so hermetic tests stay isolated.
    pub auto_discover: bool,
}

impl LocalEngineConfig {
    pub fn new(base_dir: impl Into<PathBuf>, models_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            models_dir: models_dir.into(),
            host: local_engine_defaults::DEFAULT_HOST.to_string(),
            port: local_engine_defaults::DEFAULT_PORT,
            offline_mode: true,
            binary_override: None,
            external_base_url: None,
            external_api_key: None,
            external_source: None,
            auto_discover: false,
        }
    }
}

impl std::fmt::Debug for LocalEngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalEngineConfig")
            .field("base_dir", &self.base_dir)
            .field("models_dir", &self.models_dir)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("offline_mode", &self.offline_mode)
            .field("binary_override", &self.binary_override)
            .field("external_base_url", &self.external_base_url)
            .field(
                "external_api_key",
                &self.external_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("auto_discover", &self.auto_discover)
            .finish()
    }
}

#[derive(Default)]
struct State {
    process: Option<ManagedProcess>,
    /// `process` serves the panel, which answers for no single model.
    serves_panel: bool,
    port: u16,
    api_key: Option<String>,
    /// External endpoint found via `try_rediscover`.
    discovered: Option<DiscoveredServer>,
    external_version: Option<String>,
    /// Which engine an external server is, when its health answer tells.
    external_kind: Option<EngineKind>,
    /// A server set aside for the built-in engine.
    detached: Option<Detached>,
    /// An external server answered the last probe.
    connected: bool,
    ready: bool,
    loading: bool,
    offline_mode: bool,
    active_model: Option<String>,
    loaded_models: Vec<String>,
    /// All non-helper model IDs advertised by the running server (loaded + unloaded on disk).
    server_models: Vec<String>,
    /// Models deleted since the engine started, which it may still list.
    deleted_models: Vec<String>,
    last_error: Option<String>,
    /// Bumped by `stop`, so work started earlier knows to give up.
    generation: u64,
    /// A single model was picked, so later launches serve the models folder, not the panel.
    single_model: bool,
    /// Bumped when `set_active_model` explicitly switches models, so an in-flight
    /// `reload_model` does not clobber a newer user choice.
    model_epoch: u64,
    /// When the managed server was spawned, for the uptime of a crash.
    launched_at: Option<Instant>,
    /// When the managed server last went down by itself.
    last_crash: Option<Instant>,
    /// The version the managed server last reported.
    engine_version: Option<String>,
    /// `start` brought a managed server up at least once, so a crash may be healed.
    ever_started: bool,
    /// The user stopped the server: the self-heal loop leaves it alone until `start`.
    stopped_by_user: bool,
    /// Detached from an external server in favor of Didactum's own managed engine
    /// (e.g. to load weights that live only in Didactum's models folder); skip rediscovery.
    prefer_managed: bool,
    /// A key the user entered for an external server. Wins over every discovered key.
    user_api_key: Option<String>,
}

impl State {
    fn clear_server(&mut self) {
        self.connected = false;
        self.ready = false;
        self.loading = false;
        self.api_key = None;
        self.loaded_models.clear();
        self.server_models.clear();
        self.deleted_models.clear();
    }
}

/// The model a restart loads again, unless the learner has moved on meanwhile.
pub(crate) struct ReloadMark {
    pub(crate) generation: u64,
    model_epoch: u64,
    model: Option<String>,
}

struct Inner {
    config: LocalEngineConfig,
    hardware: HardwareProfile,
    state: Mutex<State>,
    /// What this Mac's speed is judged by.
    pace: Mutex<Pace>,
    /// Launch without the engine's fastest paths.
    safe_mode: AtomicBool,
    /// The configured external server is set aside.
    config_detached: AtomicBool,
    /// Set when startup has just looked for a running server; see [`STARTUP_WINDOW`].
    startup_probed: Mutex<Option<Instant>>,
    /// Serialises start and restart. `stop` never waits for it.
    lifecycle: tokio::sync::Mutex<()>,
    /// Held while [`LocalEngineSupervisor::refresh_health`] probes; the value is the last probe's result.
    health_flight: tokio::sync::Mutex<Option<HealthFlight>>,
    /// Probes finished so far.
    health_epoch: AtomicU64,
    transfers: SharedTransfers,
    fault_observer: Mutex<Option<FaultObserver>>,
    log_ring: Arc<LogRing>,
    heal: Mutex<HealTracker>,
    /// Held while a server is brought up and its model reloaded, so a turn can wait for both
    /// and one crash is restarted once. Taken before `lifecycle`, never after.
    recovery: tokio::sync::Mutex<()>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Dropping the process closes its stdin, which stops the engine.
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        drop(state.process.take());
    }
}

/// Cheap to clone; all clones control the same server, which stops when the last
/// clone is dropped.
#[derive(Clone)]
pub struct LocalEngineSupervisor {
    inner: Arc<Inner>,
    startup_timeout: Duration,
    stop_grace: Duration,
    hf_endpoint: String,
    discovery_candidates: Option<Vec<DiscoveryCandidate>>,
    download_retry: RetryPolicy,
    metadata_retry: RetryPolicy,
    heal_policy: HealPolicy,
    probe_deadline: Duration,
    download_stall: Duration,
    /// `DIDACTUM_PANEL=1`: serve a ready panel. Off because a panel takes no tool calls.
    pub(crate) panel: bool,
    /// Legacy engine installs have been swept for this supervisor.
    swept: Arc<AtomicBool>,
}

/// What a health probe was asked about; callers asking the same thing share one probe.
#[derive(Clone, PartialEq, Eq)]
struct HealthKey {
    generation: u64,
    server: Option<(String, Option<String>)>,
}

struct HealthFlight {
    key: HealthKey,
    status: LocalEngineStatus,
}

impl LocalEngineSupervisor {
    pub fn new(config: LocalEngineConfig) -> Self {
        let hardware = probe_hardware(&config.models_dir);
        Self::with_hardware(config, hardware)
    }

    /// [`Self::new`] for a caller that has already probed this Mac, off the async runtime.
    pub fn with_hardware(config: LocalEngineConfig, hardware: HardwareProfile) -> Self {
        let state = State {
            offline_mode: config.offline_mode,
            ..State::default()
        };
        Self {
            inner: Arc::new(Inner {
                config,
                hardware,
                state: Mutex::new(state),
                pace: Mutex::default(),
                safe_mode: AtomicBool::new(false),
                config_detached: AtomicBool::new(false),
                startup_probed: Mutex::new(None),
                lifecycle: tokio::sync::Mutex::new(()),
                health_flight: tokio::sync::Mutex::new(None),
                health_epoch: AtomicU64::new(0),
                transfers: SharedTransfers::default(),
                fault_observer: Mutex::new(None),
                log_ring: Arc::new(LogRing::new()),
                heal: Mutex::new(HealTracker::default()),
                recovery: tokio::sync::Mutex::new(()),
            }),
            startup_timeout: Duration::from_secs(180),
            probe_deadline: PROBE_DEADLINE,
            download_stall: download::STALL_TIMEOUT,
            stop_grace: Duration::from_secs(3),
            hf_endpoint: download::HF_ENDPOINT.to_string(),
            discovery_candidates: None,
            download_retry: RetryPolicy::DOWNLOAD,
            metadata_retry: RetryPolicy::METADATA,
            heal_policy: HealPolicy::default(),
            panel: std::env::var_os(protocol::brand_env!("PANEL")).is_some_and(|v| v == "1"),
            swept: Arc::default(),
        }
    }

    /// How long to wait for the port to answer, and for a clean exit.
    pub fn with_timeouts(mut self, startup: Duration, stop_grace: Duration) -> Self {
        self.startup_timeout = startup;
        self.stop_grace = stop_grace;
        self
    }

    /// Use a Hugging Face mirror for direct downloads.
    /// The longest one health refresh may take, and how long a server's download may sit still.
    pub fn with_deadlines(mut self, probe: Duration, download_stall: Duration) -> Self {
        self.probe_deadline = probe;
        self.download_stall = download_stall;
        self
    }

    pub fn with_hf_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.hf_endpoint = endpoint.into();
        self
    }

    /// How direct downloads retry each file and each metadata request.
    pub fn with_retry_policies(mut self, files: RetryPolicy, metadata: RetryPolicy) -> Self {
        self.download_retry = files;
        self.metadata_retry = metadata;
        self
    }

    /// When [`Self::heal_if_crashed`] may restart a crashed server.
    pub fn with_heal_policy(mut self, policy: HealPolicy) -> Self {
        self.heal_policy = policy;
        self
    }

    /// Startup has just probed for a running server, so health checks neither repeat that
    /// probe until the launch warm-up ends.
    pub fn note_startup_probe(&self) {
        *self.startup_probed() = Some(Instant::now());
    }

    fn startup_probed(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.inner
            .startup_probed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn starting_up(&self) -> bool {
        self.startup_probed()
            .is_some_and(|at| at.elapsed() < STARTUP_WINDOW)
    }

    /// Override the loopback candidate list probed by `try_rediscover` (for tests).
    #[doc(hidden)]
    pub fn with_discovery_candidates(mut self, candidates: Vec<DiscoveryCandidate>) -> Self {
        self.discovery_candidates = Some(candidates);
        self
    }

    /// Seed an auto-discovered local server found at startup.
    ///
    /// Unlike `LocalEngineConfig::external_base_url`, a discovered server can be detached
    /// automatically if it goes down, or if the user switches to a model stored only
    /// in Didactum's own models folder.
    pub fn with_discovered_server(self, server: DiscoveredServer) -> Self {
        {
            let mut state = self.state();
            if state.external_version.is_none() {
                state.external_version = server.version.clone();
            }
            state.external_kind = server.engine;
            state.discovered = Some(server);
        }
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        self
    }

    /// Called (off any lock) for each server fault; replaces a previous observer.
    pub fn set_fault_observer(&self, observer: FaultObserver) {
        *self
            .inner
            .fault_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(observer);
    }

    /// The newest engine log lines and lifecycle notes (at most [`LOG_RING_LINES`]), oldest
    /// first. Raw text: scrub it before it leaves the process.
    pub fn recent_logs(&self) -> Vec<String> {
        self.inner.log_ring.snapshot()
    }

    /// The ring behind [`Self::recent_logs`], for readers that outlive a borrow (a panic hook).
    pub fn log_ring(&self) -> Arc<LogRing> {
        Arc::clone(&self.inner.log_ring)
    }

    /// Note a fault in the ring; for a crash, a timeout or an OOM, pull in the log tail first so
    /// the observer sees what the engine said last.
    fn note_fault(&self, fault: LocalEngineFault) {
        let ring = &self.inner.log_ring;
        let name = self.fault_name();
        let what = match fault {
            LocalEngineFault::CrashExit { exit_code, signal, uptime_s, .. } => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                let fmt = |v: Option<String>| v.unwrap_or_else(|| "-".into());
                format!(
                    "{name} exited: code={} signal={} uptime_s={}",
                    fmt(exit_code.map(|v| v.to_string())),
                    fmt(signal.map(|v| v.to_string())),
                    fmt(uptime_s.map(|v| v.to_string())),
                )
            }
            LocalEngineFault::GpuHang { .. } => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                format!("{name} stopped: the GPU no longer answered")
            }
            LocalEngineFault::StartupTimeout => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                format!("{name} did not answer within {} s", self.startup_timeout.as_secs())
            }
            LocalEngineFault::Oom507 => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                format!("{name}: HTTP 507, not enough memory to load the model")
            }
            LocalEngineFault::Auth401 => format!("{name} rejected the API key (HTTP 401)"),
            LocalEngineFault::Http(status) => format!("{name} answered HTTP {status}"),
            LocalEngineFault::SelfHealed { attempt } => {
                format!("{name} restarted after a crash (automatic restart {attempt})")
            }
            LocalEngineFault::HealCircuitOpen { restarts } => format!(
                "{name} crashed again after {restarts} automatic restarts; not restarting it for now"
            ),
        };
        ring.push(&format!("{MARK} {what}"));
    }

    /// The engine a fault is about: the connected server, else the one last launched.
    fn fault_name(&self) -> &'static str {
        match self.is_external() {
            true => engine_name(self.state().external_kind),
            false => engine_name(Some(EngineKind::Dade)),
        }
    }

    fn report(&self, fault: LocalEngineFault) {
        self.note_fault(fault);
        let observer = self
            .inner
            .fault_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(observer) = observer {
            observer(fault);
        }
    }

    /// What the exit of a managed server was. A crash soon after another changes how it runs next.
    fn crashed(&self, status: &ExitStatus, launched_at: Option<Instant>) -> LocalEngineFault {
        let safe_mode = self.safe_mode();
        if !status.success() {
            self.note_crash();
        }
        let exit_code = status.code();
        let shell_signal = exit_code.map(|code| code - SIGNAL_EXIT_BASE).filter(|n| (1..32).contains(n));
        LocalEngineFault::CrashExit {
            exit_code,
            signal: status.signal().or(shell_signal),
            uptime_s: launched_at.map(|t| t.elapsed().as_secs()),
            safe_mode,
        }
    }

    /// On the second crash within a minute, give up an engine update, else the fastest paths.
    fn note_crash(&self) {
        let now = Instant::now();
        let last = self.state().last_crash.replace(now);
        if last.is_none_or(|at| now.duration_since(at) > CRASH_PAIR_WINDOW) {
            return;
        }
        if engine_update::roll_back(&self.inner.config.base_dir) {
            self.state().last_crash = None;
        } else if !self.inner.safe_mode.swap(true, AtomicOrdering::SeqCst) {
            tracing::warn!("the engine crashed twice within a minute; it restarts in safe mode");
        }
    }

    /// Whether the managed server runs without its fastest paths, because it kept crashing.
    pub fn safe_mode(&self) -> bool {
        self.inner.safe_mode.load(AtomicOrdering::SeqCst)
    }

    /// Leave safe mode, restarting a server that is up.
    pub async fn retry_full_speed(&self) -> Result<LocalEngineStatus> {
        if self.inner.safe_mode.swap(false, AtomicOrdering::SeqCst) {
            self.state().last_crash = None;
            *self.inner.heal.lock().unwrap_or_else(PoisonError::into_inner) = HealTracker::default();
            let mark = self.reload_mark();
            if self.restart_managed().await? {
                self.reload_marked(mark).await;
            }
        }
        Ok(self.status())
    }

    /// The version the managed server last reported.
    pub fn engine_version(&self) -> Option<String> {
        self.state().engine_version.clone()
    }

    /// Keep every other start, restart and turn waiting.
    pub(crate) async fn hold_server(&self) -> (tokio::sync::MutexGuard<'_, ()>, tokio::sync::MutexGuard<'_, ()>) {
        (self.inner.recovery.lock().await, self.inner.lifecycle.lock().await)
    }

    pub(crate) fn reload_mark(&self) -> ReloadMark {
        let state = self.state();
        ReloadMark {
            generation: state.generation,
            model_epoch: state.model_epoch,
            model: state.active_model.clone(),
        }
    }

    pub(crate) async fn reload_marked(&self, mark: ReloadMark) {
        self.reload_model(mark.generation, mark.model_epoch, mark.model).await;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn configured_external_url(&self) -> Option<String> {
        if self.inner.config_detached.load(AtomicOrdering::SeqCst) {
            return None;
        }
        let url = self.inner.config.external_base_url.as_deref()?;
        let url = url.trim().trim_end_matches('/');
        let url = url.strip_suffix("/v1").unwrap_or(url);
        (!url.is_empty()).then(|| url.to_string())
    }

    fn external_url(&self) -> Option<String> {
        if let Some(url) = self.configured_external_url() {
            return Some(url);
        }
        self.state()
            .discovered
            .as_ref()
            .map(|d| d.base_url.clone())
    }

    /// Server root, without `/v1`. `None` while nothing is running, including a managed
    /// server that has just exited.
    pub fn base_url(&self) -> Option<String> {
        self.reap();
        self.current_url()
    }

    /// [`Self::base_url`] without noticing an exit, for callers that do that themselves.
    fn current_url(&self) -> Option<String> {
        if let Some(url) = self.external_url() {
            return Some(url);
        }
        let state = self.state();
        state.process.as_ref()?;
        let host = match self.inner.config.host.as_str() {
            "0.0.0.0" => "127.0.0.1".to_string(),
            "::" => "[::1]".to_string(),
            host if host.contains(':') => format!("[{host}]"),
            host => host.to_string(),
        };
        Some(format!("http://{host}:{}", state.port))
    }

    /// Bearer key for `base_url`. For a managed server it lives only in memory
    /// and changes at every launch.
    pub fn api_key(&self) -> Option<String> {
        let state = self.state();
        if self.configured_external_url().is_some() {
            return state
                .user_api_key
                .clone()
                .or_else(|| self.inner.config.external_api_key.clone());
        }
        if let Some(discovered) = &state.discovered {
            return state
                .user_api_key
                .clone()
                .or_else(|| discovered.api_key.clone());
        }
        state.api_key.clone()
    }

    /// Use `key` for an external server (configured or discovered), in place of any key found
    /// on this Mac. `None` or blank goes back to discovery. A managed server keeps its own.
    /// Takes effect at the next `refresh_health`.
    pub fn set_external_api_key(&self, key: Option<String>) {
        let mut state = self.state();
        state.user_api_key = key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        if matches!(
            state.last_error.as_deref(),
            Some(KEY_REJECTED | SERVER_KEY_REJECTED)
        ) {
            state.last_error = None;
        }
    }

    /// Whether the user entered a key for an external server.
    pub fn has_user_api_key(&self) -> bool {
        self.state().user_api_key.is_some()
    }

    pub(crate) fn server(&self) -> Option<Server> {
        Some(Server {
            base_url: self.current_url()?,
            api_key: self.api_key(),
        })
    }

    pub(crate) fn config(&self) -> &LocalEngineConfig {
        &self.inner.config
    }

    /// Current state without touching the network.
    pub fn status(&self) -> LocalEngineStatus {
        self.reap();
        let configured_external = self.configured_external_url().is_some();
        let external = self.external_url().is_some();
        let binary = (!external).then(|| self.dade_binary()).flatten();
        let base_url = self.current_url();
        let mut hardware = self.inner.hardware.clone();
        let free = free_disk_bytes(&self.inner.config.models_dir);
        hardware.free_disk_gb = (free as f64 / 1e8).round() / 10.0;

        let state = self.state();
        let running = state.process.is_some() || state.connected;
        // The shipped engine's version is the app's.
        let local_engine_version = external.then(|| state.external_version.clone()).flatten();
        let install_source = if configured_external {
            Some(
                self.inner
                    .config
                    .external_source
                    .clone()
                    .unwrap_or_else(|| "external".to_string()),
            )
        } else if let Some(discovered) = &state.discovered {
            Some(discovered.source.clone())
        } else {
            binary.as_ref().map(|b| b.source.to_string())
        };
        let last_error = state.last_error.clone();
        let served_model_name = state
            .active_model
            .as_ref()
            .filter(|m| !m.is_empty())
            .or_else(|| state.loaded_models.iter().find(|m| !m.is_empty()))
            .map(|m| model_short_name(m));
        LocalEngineStatus {
            served_model_name,
            installed: external || binary.is_some(),
            install_source,
            binary_path: binary.map(|b| b.path.display().to_string()),
            local_engine_version,
            running,
            loading: running && state.loading,
            offline_mode: state.offline_mode,
            base_url: base_url.filter(|_| running),
            active_model: state.active_model.clone(),
            loaded_models: state.loaded_models.clone(),
            hardware,
            last_error,
            safe_mode: !external && self.safe_mode(),
        }
    }

    /// Notice a server that exited by itself.
    fn reap(&self) {
        let mut state = self.state();
        let Some(status) = state.process.as_mut().and_then(ManagedProcess::exited) else {
            return;
        };
        let key = state.api_key.clone();
        let launched_at = state.launched_at.take();
        state.process = None;
        state.clear_server();
        state.last_error = Some(self.exit_report(&status.to_string(), key.as_deref()));
        drop(state);
        let fault = self.crashed(&status, launched_at);
        self.report(fault);
    }

    fn log_path(&self) -> PathBuf {
        self.inner.config.base_dir.join("logs/didactum-engine.log")
    }

    fn exit_report(&self, status: &str, key: Option<&str>) -> String {
        let log = std::fs::read(self.log_path()).unwrap_or_default();
        let log = String::from_utf8_lossy(&log[log.len().saturating_sub(2000)..]).into_owned();
        let log = match key {
            Some(key) => log.replace(key, "<api-key>"),
            None => log,
        };
        let name = engine_name(Some(EngineKind::Dade));
        format!("{name} exited ({status}). {}", log.trim())
    }

    /// Start the server and return once its port answers. It may still be
    /// preloading (`loading: true`). Does nothing if already running.
    pub async fn start(&self) -> Result<LocalEngineStatus> {
        let generation = self.state().generation;
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.external_url().is_some() {
            let status = self.refresh_health().await;
            return match status.running {
                true => {
                    let mut state = self.state();
                    if state.generation == generation {
                        state.stopped_by_user = false;
                    }
                    Ok(status)
                }
                false => {
                    Err(LocalEngineError::Unavailable(status.last_error.unwrap_or_else(
                        || "the connected server is not reachable".into(),
                    )))
                }
            };
        }
        self.reap();
        let launched = self.state().process.is_none();
        if launched {
            if let Err(error) = self.launch(generation).await {
                let mut state = self.state();
                // A start the user cancelled is not a fault to display.
                if state.generation == generation {
                    state.last_error = Some(error.to_string());
                }
                return Err(error);
            }
        }
        {
            let mut state = self.state();
            if state.generation == generation && state.process.is_some() {
                state.ever_started = true;
                state.stopped_by_user = false;
                drop(state);
                // A start the user asked for gets a fresh restart budget.
                if launched {
                    *self.inner.heal.lock().unwrap_or_else(PoisonError::into_inner) =
                        HealTracker::default();
                }
            }
        }
        Ok(self.status())
    }

    /// Free the space of engine installs that are no longer run, once, behind the caller.
    /// Only while the current engine is here to take their place.
    fn sweep_legacy_installs(&self) {
        if self.dade_binary().is_none() || self.swept.swap(true, AtomicOrdering::SeqCst) {
            return;
        }
        let base_dir = self.inner.config.base_dir.clone();
        tokio::task::spawn_blocking(move || {
            let report = cleanup::reclaim_legacy_engines(&base_dir);
            if report.reclaimed_bytes > 0 {
                tracing::info!(
                    removed_entries = report.removed_entries,
                    reclaimed_bytes = report.reclaimed_bytes,
                    "removed legacy engine installs"
                );
            }
        });
    }

    /// Spawn and wait for the port. A server that will not serve is stopped. The caller
    /// holds the lifecycle lock.
    pub(crate) async fn launch(&self, generation: u64) -> Result<()> {
        let model = self.state().active_model.clone();
        let Some(binary) = self.engine_for(model.as_deref()) else {
            return Err(match self.dade_binary() {
                Some(_) => unsupported_model(model.as_deref().unwrap_or_default()),
                None => LocalEngineError::NotFound("the on-device engine is not installed".into()),
            });
        };
        let Err(error) = self.launch_engine(generation, binary).await else {
            return Ok(());
        };
        if self.state().generation == generation {
            let process = {
                let mut state = self.state();
                state.clear_server();
                state.process.take()
            };
            if let Some(process) = process {
                self.shut_down(process).await?;
            }
        }
        Err(error)
    }

    async fn launch_engine(&self, generation: u64, binary: DetectedBinary) -> Result<()> {
        let config = &self.inner.config;
        let name = engine_name(Some(EngineKind::Dade));
        let cancelled = || LocalEngineError::Conflict(format!("{name} start was cancelled"));
        if self.state().generation != generation {
            return Err(cancelled());
        }
        for dir in [&config.base_dir, &config.models_dir] {
            std::fs::create_dir_all(dir).map_err(LocalEngineError::io("create engine folders"))?;
        }
        self.sweep_legacy_installs();

        let port = choose_port(&config.host, config.port)?;
        let key = new_api_key();
        // A learner who picked a single model gets it, not the panel.
        let picked = self.state().single_model;
        let panel_dir = if picked {
            None
        } else {
            self.ready_panel().await
        };
        let serves_panel = panel_dir.is_some();
        let command = DadeEngine
            .launch_spec(&LaunchConfig {
                binary: binary.path,
                host: config.host.clone(),
                port,
                models_dir: config.models_dir.clone(),
                api_key: Some(key.clone()),
                panel_dir,
                safe_mode: self.safe_mode(),
            })
            .command();

        let process = ManagedProcess::spawn(&command, &self.log_path(), self.stop_grace)?;
        let unwanted = {
            let mut state = self.state();
            if state.generation != generation {
                Some(process)
            } else {
                state.clear_server();
                state.process = Some(process);
                state.serves_panel = serves_panel;
                state.launched_at = Some(Instant::now());
                state.port = port;
                state.api_key = Some(key.clone());
                state.loading = true;
                state.last_error = None;
                self.inner
                    .log_ring
                    .push(&format!("{MARK} {name} launched on port {port}"));
                None
            }
        };
        if let Some(process) = unwanted {
            self.shut_down(process).await?;
            return Err(cancelled());
        }

        let deadline = Instant::now() + self.startup_timeout;
        loop {
            let server = self.server();
            let exit = {
                let mut state = self.state();
                if state.generation != generation {
                    return Err(cancelled());
                }
                if state.process.is_none() {
                    let why = state.last_error.clone();
                    return Err(LocalEngineError::Unavailable(
                        why.unwrap_or_else(|| format!("{name} exited while starting")),
                    ));
                }
                let exit = state.process.as_mut().and_then(ManagedProcess::exited);
                if let Some(status) = &exit {
                    let launched_at = state.launched_at.take();
                    state.process = None;
                    state.clear_server();
                    drop(state);
                    let fault = self.crashed(status, launched_at);
                    self.report(fault);
                }
                exit
            };
            if let Some(status) = exit {
                return Err(LocalEngineError::Unavailable(
                    self.exit_report(&status.to_string(), Some(&key)),
                ));
            }
            if let Some(server) = server {
                let limit = tokio::time::Instant::now() + self.probe_deadline;
                let (health, _) = probe(&server, limit).await;
                if !matches!(health, HealthProbe::Down(_)) {
                    check_dade_contract(&server).await?;
                    self.apply(generation, &server, health, limit).await;
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                self.report(LocalEngineFault::StartupTimeout);
                self.terminate().await?;
                return Err(LocalEngineError::Unavailable(format!(
                    "{name} did not answer within {} s",
                    self.startup_timeout.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// A server whose GPU work never returns answers `/health` and nothing else. Stopped here, it
    /// is restarted as a crashed one is.
    async fn stop_hung(&self, generation: u64) {
        let (process, launched_at) = {
            let mut state = self.state();
            if state.generation != generation {
                return;
            }
            let launched_at = state.launched_at.take();
            state.clear_server();
            state.last_error = Some("The graphics chip stopped answering, so the engine was restarted.".into());
            (state.process.take(), launched_at)
        };
        let Some(process) = process else {
            return;
        };
        let safe_mode = self.safe_mode();
        self.note_crash();
        self.report(LocalEngineFault::GpuHang {
            uptime_s: launched_at.map(|t| t.elapsed().as_secs()),
            safe_mode,
        });
        if let Err(error) = self.shut_down(process).await {
            tracing::warn!(%error, "could not stop the hung engine");
        }
    }

    /// Stop a managed server that says its GPU hung, so that healing restarts it. A server that is
    /// starting, loading or being replaced is left to whoever is doing that.
    async fn stop_if_hung(&self) {
        let watched = {
            let state = self.state();
            state.process.as_ref().filter(|_| !state.loading).map(|p| (state.generation, p.pids()))
        };
        let (Some((generation, pids)), Some(server)) = (watched, self.server()) else {
            return;
        };
        let deadline = tokio::time::Instant::now() + WATCHDOG_DEADLINE;
        if !matches!(probe(&server, deadline).await.0, HealthProbe::Ready { gpu_stalled: true, .. }) {
            return;
        }
        let Ok(_lifecycle) = self.inner.lifecycle.try_lock() else {
            return;
        };
        // The answer is about this process, not one started since.
        if self.process_ids() == Some(pids) {
            self.stop_hung(generation).await;
        }
    }

    /// Record a health result, and the loaded models when it is up.
    async fn apply(
        &self,
        generation: u64,
        server: &Server,
        health: HealthProbe,
        deadline: tokio::time::Instant,
    ) {
        let listing = match health {
            HealthProbe::Down(_) => None,
            _ => Some(get_by(server, "/v1/models/status", deadline).await),
        };
        let external = self.external_url().is_some();
        if !external && matches!(health, HealthProbe::Ready { gpu_stalled: true, .. }) {
            return self.stop_hung(generation).await;
        }
        let deleted = self.deleted_under_engine();
        let present = |mut ids: Vec<String>| {
            ids.retain(|id| external || !deleted(id));
            ids
        };
        let status_models = listing.as_ref().and_then(|res| match res {
            Ok((200, value)) => Some(present(extract_status_models(value))),
            _ => None,
        });
        let all_status_models = listing.as_ref().and_then(|res| match res {
            Ok((200, value)) => Some(present(extract_all_status_models(value))),
            _ => None,
        });
        let need_v1_models = match (&health, &listing, &status_models) {
            (HealthProbe::Down(_), _, _) => false,
            (_, Some(Ok((401 | 403, _))), _) => false,
            (_, _, Some(models)) if !models.is_empty() => false,
            _ => true,
        };
        let fallback_models = if need_v1_models {
            Some(get_by(server, "/v1/models", deadline).await)
        } else {
            None
        };
        let configured_external = self.configured_external_url().is_some();
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        let mut health_default_model: Option<String> = None;
        // Health clears `last_error` below; a rejection already reported stays reported.
        let previous_error = state.last_error.clone();
        match health {
            HealthProbe::Ready {
                default_model,
                version,
                ..
            } => {
                health_default_model = default_model.filter(|m| external || !deleted(m));
                match external {
                    true => state.external_version = version.or(state.external_version.take()),
                    false => state.engine_version = version.or(state.engine_version.take()),
                }
                state.ready = true;
                state.loading = false;
                state.connected = external;
                state.last_error = None;
            }
            HealthProbe::Loading => {
                state.loading = true;
                state.connected = external;
                state.last_error = None;
            }
            HealthProbe::Down(why) => {
                state.connected = false;
                // If a dynamically discovered server disappeared, clear it so a
                // future refresh can rediscover or fall back to local launch.
                if !configured_external && state.discovered.is_some() {
                    state.discovered = None;
                    state.external_version = None;
                }
                // A managed server that has never answered is still starting;
                // one that answered before and went quiet is in trouble.
                state.loading = !external && !state.ready;
                if external || state.ready {
                    state.last_error = Some(why);
                }
            }
        }
        let mut key_newly_rejected = false;
        if let Some(Ok((401 | 403, _))) = listing {
            let rejected = match external {
                false => KEY_REJECTED,
                true => SERVER_KEY_REJECTED,
            };
            key_newly_rejected = previous_error.as_deref() != Some(rejected);
            state.last_error = Some(rejected.into());
        } else if let Some(models) = status_models.filter(|m| !m.is_empty()) {
            state.loaded_models = models;
            if let Some(all) = all_status_models.filter(|m| !m.is_empty()) {
                state.server_models = all;
            }
        } else if let Some(Ok((200, value))) = fallback_models {
            let ids: Vec<String> = value["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect();
            let ids = present(ids);
            state.loaded_models = ids.clone();
            state.server_models = ids;
        }
        if state.server_models.is_empty() && !state.loaded_models.is_empty() {
            state.server_models = state.loaded_models.clone();
        }
        if state.loaded_models.is_empty() {
            if let Some(default_model) = health_default_model.clone() {
                state.loaded_models.push(default_model);
            }
        }
        if !state.loaded_models.is_empty() {
            let need_pick = match state.active_model.as_deref() {
                None => true,
                Some(cur) if cur.trim().is_empty() => true,
                Some(cur) if !state.loaded_models.iter().any(|m| m == cur) => true,
                _ => false,
            };
            if need_pick {
                let picked = health_default_model
                    .filter(|m| state.loaded_models.iter().any(|x| x == m))
                    .or_else(|| {
                        state
                            .loaded_models
                            .iter()
                            .find(|m| !family_label(model_family(m)).is_empty())
                            .cloned()
                    })
                    .or_else(|| state.loaded_models.first().cloned());
                state.active_model = picked;
            }
        }
        drop(state);
        if key_newly_rejected {
            self.report(LocalEngineFault::Auth401);
        }
    }

    /// Dynamically probe for an already-running local model server started after
    /// Didactum launched. Returns `true` if one was found and bound.
    pub async fn try_rediscover(&self) -> bool {
        if self.external_url().is_some()
            || self.state().process.is_some()
            || self.state().prefer_managed
            || self.inner.config.binary_override.is_some()
            || discover::autodiscover_disabled()
        {
            return false;
        }
        // A key the user entered wins in `api_key`, whatever discovery settles on.
        let found = match &self.discovery_candidates {
            Some(candidates) => probe_candidates(candidates).await,
            None => discover_external_server().await,
        };
        let Some(server) = found else {
            return false;
        };
        let mut state = self.state();
        if self.configured_external_url().is_some()
            || state.discovered.is_some()
            || state.process.is_some()
            || state.prefer_managed
        {
            return false;
        }
        if state.external_version.is_none() {
            state.external_version = server.version.clone();
        }
        state.external_kind = server.engine;
        state.discovered = Some(server);
        state.last_error = None;
        drop(state);
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        if self.chose_on_device() {
            self.detach_server();
            return false;
        }
        true
    }

    /// Probe `/health` and update the state. Callers that overlap share one probe.
    pub async fn refresh_health(&self) -> LocalEngineStatus {
        // Read on its own line: the state lock must be free again for `server()`.
        let generation = self.state().generation;
        let key = HealthKey {
            generation,
            server: self.server().map(|s| (s.base_url, s.api_key)),
        };
        let seen = self.inner.health_epoch.load(AtomicOrdering::SeqCst);
        let mut flight = self.inner.health_flight.lock().await;
        if self.inner.health_epoch.load(AtomicOrdering::SeqCst) != seen {
            if let Some(last) = flight.as_ref().filter(|last| last.key == key) {
                return last.status.clone();
            }
        }
        let status = self.probe_health().await;
        *flight = Some(HealthFlight {
            key,
            status: status.clone(),
        });
        self.inner.health_epoch.fetch_add(1, AtomicOrdering::SeqCst);
        status
    }

    /// An unshared probe, for callers that just changed what the server holds.
    async fn probe_health(&self) -> LocalEngineStatus {
        // One budget for every step, so a wedged port never stalls a caller for their sum.
        let deadline = tokio::time::Instant::now() + self.probe_deadline;
        self.reap();
        let starting_up = self.starting_up();
        if self.inner.config.auto_discover
            && !starting_up
            && self.external_url().is_none()
            && self.state().process.is_none()
            && !self.state().prefer_managed
            && self.inner.config.binary_override.is_none()
        {
            let _ = timeout_at(deadline, self.try_rediscover()).await;
        }
        let generation = self.state().generation;
        if let Some(server) = self.server() {
            let (health, kind) = probe(&server, deadline).await;
            if kind.is_some() && self.external_url().is_some() {
                let mut state = self.state();
                if state.generation == generation {
                    state.external_kind = kind;
                }
            }
            self.apply(generation, &server, health, deadline).await;
        }
        self.status()
    }

    /// Stop the managed server (or disconnect from an external one) and wait
    /// until none of its processes remain. Also cancels a start in progress.
    pub async fn stop(&self) -> Result<()> {
        {
            let mut state = self.state();
            state.generation += 1;
            state.last_error = None;
            state.stopped_by_user = true;
        }
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let result = self.terminate().await;
        // A start in flight sees the new generation; wait until it has cleaned
        // up anything it spawned.
        drop(self.inner.lifecycle.lock().await);
        result
    }

    pub(crate) async fn terminate(&self) -> Result<()> {
        let process = {
            let mut state = self.state();
            state.clear_server();
            state.discovered = None;
            state.external_version = None;
            state.external_kind = None;
            state.process.take()
        };
        match process {
            Some(process) => self.shut_down(process).await,
            None => Ok(()),
        }
    }

    /// Keeps `panel.json` in step with the installed models; its folder, when it is to be served.
    async fn ready_panel(&self) -> Option<PathBuf> {
        let hardware = self.inner.hardware.clone();
        let models_dir = self.inner.config.models_dir.clone();
        let dir = self.inner.config.base_dir.join(PANEL_MODEL);
        let opted_in = self.panel;
        let ram_gb = hardware.total_ram_gb;
        let task = tokio::task::spawn_blocking(move || {
            match panel::sync_dual_panel(&hardware, &models_dir, &dir) {
                Ok(written) => written
                    .filter(|_| opted_in && panel::servable(&dir, ram_gb))
                    .map(|_| dir),
                Err(error) => {
                    tracing::warn!(%error, "could not prepare the model panel");
                    None
                }
            }
        });
        task.await.ok().flatten()
    }

    async fn shut_down(&self, process: ManagedProcess) -> Result<()> {
        let grace = self.stop_grace;
        let result = tokio::task::spawn_blocking(move || process.shutdown(grace))
            .await
            .map_err(|e| LocalEngineError::Internal(format!("stop task failed: {e}")))?;
        result
    }

    /// Governs what Didactum itself may contact; the engine is unaffected.
    pub async fn set_offline_mode(&self, offline: bool) -> Result<LocalEngineStatus> {
        self.state().offline_mode = offline;
        Ok(self.status())
    }

    async fn best_effort_unload(server: &Server, model_id: &str) {
        let path = format!("/v1/models/{}/unload", encode_segment(model_id));
        match server
            .call_within(Method::POST, &path, None, Duration::from_secs(30))
            .await
        {
            Ok((200 | 404, _)) => {}
            Ok((status, body)) => {
                tracing::warn!(
                    model = model_id,
                    status,
                    body = %body,
                    "unload before model swap returned non-success status"
                );
            }
            Err(error) => {
                tracing::warn!(
                    model = model_id,
                    %error,
                    "unload before model swap failed"
                );
            }
        }
    }

    /// Unload every model but `keep`, so a reply refused with HTTP 507 has room to run.
    pub async fn reclaim_memory(&self, keep: &str) {
        self.refresh_health().await;
        let Some(server) = self.server() else {
            return;
        };
        let keep_id = Self::resolve_server_model_id(&server, keep)
            .await
            .unwrap_or_else(|| keep.to_string());
        let others: Vec<String> = self
            .state()
            .loaded_models
            .iter()
            .filter(|m| !m.is_empty() && **m != keep_id && m.as_str() != keep)
            .cloned()
            .collect();
        for other in &others {
            Self::best_effort_unload(&server, other).await;
        }
    }

    /// Ask the server what loading `model_id` would take. Asking changes nothing there.
    async fn plan_switch(server: &Server, model_id: &str) -> SwitchPlan {
        let path = format!("/v1/models/{}/plan", encode_segment(model_id));
        match server.call_within(Method::GET, &path, None, Duration::from_secs(5)).await {
            Ok((200, body)) => SwitchPlan::parse(&body),
            _ => SwitchPlan::Unsupported,
        }
    }

    async fn best_effort_restore_previous(server: &Option<Server>, previously_loaded: &[String]) {
        let Some(server) = server else {
            return;
        };
        let Some(previous) = previously_loaded.first() else {
            return;
        };
        let path = format!("/v1/models/{}/load", encode_segment(previous));
        if let Err(error) = server
            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
            .await
        {
            tracing::warn!(
                model = previous,
                %error,
                "could not restore previous model after failed swap"
            );
        }
    }

    /// Choose the model to serve. A model the connected server does not have moves to the
    /// built-in engine, and one only a set-aside server has moves back. A move that fails
    /// is undone, so the tutor that was answering still does.
    pub async fn set_active_model(&self, model_id: &str) -> Result<LocalEngineStatus> {
        if model_id.is_empty() || model_id.chars().any(char::is_control) {
            return Err(LocalEngineError::InvalidInput("invalid model id".into()));
        }
        let (previous, model_epoch) = {
            let mut state = self.state();
            state.model_epoch += 1;
            (state.active_model.clone(), state.model_epoch)
        };
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let returned = self.only_set_aside_serves(model_id).await;
        if returned {
            self.reattach_server().await;
            self.probe_health().await;
        }
        let mut left = false;
        let result = self.switch_model(model_id, &mut left).await;
        match &result {
            Ok(_) => self.remember_choice(model_id),
            Err(_) if left => {
                self.reattach_server().await;
                self.state().active_model = previous;
                self.probe_health().await;
            }
            Err(_) if returned => {
                self.detach_server();
                let generation = {
                    let mut state = self.state();
                    // A discovered server that dropped during the move left nothing to detach.
                    state.prefer_managed = true;
                    state.active_model = previous.clone();
                    state.generation
                };
                match self.start().await {
                    Ok(_) => self.reload_model(generation, model_epoch, previous).await,
                    Err(error) => tracing::warn!(%error, "could not restart the built-in engine"),
                }
            }
            Err(_) => {}
        }
        result
    }

    /// Load `model_id`, auto-starting a stopped managed server when installed and unloading
    /// previously loaded models to avoid HTTP 507 OOM on constrained Macs. When no binary is
    /// installed, the choice is simply recorded. `left` is set on leaving a connected server.
    async fn switch_model(&self, model_id: &str, left: &mut bool) -> Result<LocalEngineStatus> {
        for attempt in 0..2 {
            // An external server is always asked: it may not have been probed yet.
            let external = self.external_url().is_some();
            let target = match external {
                true => None,
                false => self.engine_for(Some(model_id)),
            };
            // Refused before anything is unloaded from the server that is working.
            if !external
                && target.is_none()
                && (self.dade_binary().is_some()
                    || (models_dir_has_model(&self.inner.config.models_dir, model_id)
                        && !self.builtin_can_run(model_id)))
            {
                return Err(unsupported_model(model_id));
            }
            // A panel serves only itself: relaunch on the models folder for a single model.
            if !external && model_id != PANEL_MODEL {
                let leave_panel = {
                    let mut state = self.state();
                    state.single_model = true;
                    state.process.is_some() && state.serves_panel
                };
                if leave_panel {
                    {
                        let mut state = self.state();
                        state.active_model = Some(model_id.to_string());
                        state.loaded_models.clear();
                    }
                    self.restart_managed().await?;
                }
            }
            if external && self.state().loaded_models.iter().any(|m| m == model_id) {
                let mut state = self.state();
                state.active_model = Some(model_id.to_string());
                state.last_error = None;
                drop(state);
                return Ok(self.status());
            }
            // Auto-start the managed server if installed and currently stopped.
            if !external && !self.status().running && target.is_some() {
                self.state().active_model = Some(model_id.to_string());
                self.start().await?;
            }
            let reachable = external || self.status().running;
            if let Some(server) = self.server().filter(|_| reachable) {
                let to_unload = {
                    let state = self.state();
                    let mut others: Vec<String> = state
                        .loaded_models
                        .iter()
                        .filter(|m| !m.is_empty() && m.as_str() != model_id)
                        .cloned()
                        .collect();
                    if let Some(active) = state
                        .active_model
                        .as_ref()
                        .filter(|m| !m.is_empty() && m.as_str() != model_id)
                    {
                        if !others.iter().any(|m| m == active) {
                            others.push(active.clone());
                        }
                    }
                    others
                };

                let resolved = Self::resolve_server_model_id(&server, model_id).await;
                let mut listed = resolved.is_some();
                let mut target_id = resolved.unwrap_or_else(|| model_id.to_string());

                let plan = match to_unload.is_empty() {
                    true => SwitchPlan::Unsupported,
                    false => Self::plan_switch(&server, &target_id).await,
                };
                // Refused while the model that is answering is still loaded.
                if let SwitchPlan::NeedsMoreMemory(reason) = &plan {
                    let detail = reason.as_deref().unwrap_or_default();
                    tracing::warn!(model_id, detail, "the server has no room for this model; keeping the one it serves");
                    return Err(LocalEngineError::Unavailable(friendly_oom_message(model_id, detail)));
                }
                // Swap out previously loaded models on the managed server before loading the new
                // one, unless it makes the room itself. What we never took out needs no putting back.
                let mut unloaded: &[String] = &[];
                if !external && !to_unload.is_empty() && plan == SwitchPlan::Unsupported {
                    for other in &to_unload {
                        Self::best_effort_unload(&server, other).await;
                    }
                    unloaded = &to_unload;
                }
                let first = {
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await
                };
                let mut answer = match first {
                    Ok(answer) => answer,
                    Err(_)
                        if external
                            && attempt == 0
                            && !listed
                            && self.can_leave_server_for(model_id) =>
                    {
                        self.detach_server();
                        *left = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if answer.0 == 404 {
                    // Added after the server started: ask it to rescan, re-resolve the canonical
                    // server ID (which may include an owner prefix), and retry once.
                    let _ = server.call(Method::POST, "/admin/api/reload", None).await;
                    if let Some(resolved) = Self::resolve_server_model_id(&server, model_id).await {
                        listed = true;
                        target_id = resolved;
                    }
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    answer = server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await?;
                }
                // If the managed server still returns 404 (e.g. /admin/api/reload required admin auth or was
                // unsupported) while valid weights exist in Didactum's models_dir, restart it
                // so it rescans models_dir on startup, then retry loading.
                if answer.0 == 404
                    && !external
                    && models_dir_has_model(&self.inner.config.models_dir, model_id)
                    && self.restart_to_rescan_models().await?
                {
                    if let Some(restarted) = self.server() {
                        if let Some(resolved) =
                            Self::resolve_server_model_id(&restarted, model_id).await
                        {
                            target_id = resolved;
                        }
                        let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                        answer = restarted
                            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                            .await?;
                    }
                }
                // HTTP 507 OOM auto-swap retry (even on external servers): unload all differing models.
                if answer.0 == 507 && !to_unload.is_empty() {
                    let active_server = self.server().unwrap_or(server);
                    for other in &to_unload {
                        Self::best_effort_unload(&active_server, other).await;
                    }
                    unloaded = &to_unload;
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    answer = active_server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await?;
                }
                let (status, body) = answer;
                if external
                    && attempt == 0
                    && !listed
                    && !matches!(status, 200 | 507)
                    && self.can_leave_server_for(model_id)
                {
                    tracing::info!(
                        model_id,
                        "the connected server lacks this model; running it on the built-in engine"
                    );
                    self.detach_server();
                    *left = true;
                    continue;
                }
                let detail = body["detail"]
                    .as_str()
                    .or(body["error"]["message"].as_str())
                    .unwrap_or("no detail");
                match status {
                    200 => {}
                    // A `dade`, or a router in front of one, has no load route but serves what
                    // it lists.
                    404 if external && listed => {}
                    404 => {
                        if external {
                            return Err(self.missing_on_server(model_id));
                        }
                        Self::best_effort_restore_previous(&self.server(), unloaded).await;
                        return Err(LocalEngineError::NotFound(format!(
                            "{} has no model named {model_id}",
                            self.serving_name()
                        )))
                    }
                    507 => {
                        tracing::warn!(
                            model_id,
                            detail,
                            "HTTP 507: the memory guard rejected the model load"
                        );
                        self.report(LocalEngineFault::Oom507);
                        if !external {
                            Self::best_effort_restore_previous(&self.server(), unloaded).await;
                        }
                        return Err(LocalEngineError::Unavailable(friendly_oom_message(
                            model_id, detail,
                        )))
                    }
                    _ => {
                        self.report(LocalEngineFault::Http(status));
                        if !external {
                            Self::best_effort_restore_previous(&self.server(), unloaded).await;
                        }
                        return Err(LocalEngineError::Unavailable(format!(
                            "could not load {model_id} (HTTP {status}): {detail}"
                        )))
                    }
                }
                self.state().active_model = Some(target_id);
            } else {
                self.state().active_model = Some(model_id.to_string());
            }
            return Ok(self.probe_health().await);
        }
        unreachable!("switch_model always returns within two attempts")
    }

    /// Download a repository into the models folder, reporting progress.
    ///
    /// A running online server (or an external one) does the download itself.
    /// Otherwise, including in offline mode, Didactum fetches it directly:
    /// offline mode keeps the inference server off the network, while a download
    /// the user asks for is their consent to this one transfer.
    pub async fn download_model(&self, repo_id: &str, progress: ProgressSink) -> Result<()> {
        let result = self.fetch_model(repo_id, &progress).await;
        match &result {
            Ok(()) => emit(&progress, "done", format!("{repo_id} is ready"), None),
            Err(LocalEngineError::Cancelled(msg)) => emit_stopped(&progress, "cancelled", msg.clone()),
            Err(LocalEngineError::Paused(msg)) => emit_stopped(&progress, "paused", msg.clone()),
            Err(error) => emit_error(&progress, error),
        }
        result
    }

    /// Signal an active download to abort (see [`model_ids_match`]), or all of them when
    /// `repo_id` is `None`. Also cleans up any matching paused partial staging directory under
    /// `models/.downloads/` when no matching transfer is active. Returns `true` if at least one
    /// active transfer was signalled or paused partial staging directory was removed.
    pub fn cancel_download(&self, repo_id: Option<&str>) -> bool {
        let target = repo_id.map(str::trim).filter(|s| !s.is_empty());
        let (signalled, active, deleting) =
            transfers::stop_and_snapshot(&self.inner.transfers, target, Stop::Cancel);
        let discarded = !deleting
            && crate::download::discard_paused_staging(
                &self.inner.config.models_dir,
                target,
                &active,
            );
        signalled || discarded
    }

    /// Like [`Self::cancel_download`], keeping what has arrived: the next
    /// [`Self::download_model`] goes on from there.
    pub fn pause_download(&self, repo_id: Option<&str>) -> bool {
        let target = repo_id.map(str::trim).filter(|s| !s.is_empty());
        transfers::stop(&self.inner.transfers, target, Stop::Pause)
    }

    /// Remove a single locally installed model from disk. Refuses while a matching download is
    /// in flight, stops the managed engine first if that is the model it serves (or would come
    /// back with after a crash), and has an engine serving a different model rescan its folder.
    pub async fn delete_model(&self, model_id: &str) -> Result<ModelCleanupReport> {
        let requested = model_id.trim();
        cleanup::validate_model_id(requested)?;
        let hold = DeleteHold::new(&self.inner.transfers, Some(requested))?;
        let models_dir = self.inner.config.models_dir.clone();
        // Nothing is stopped for a model that is not there.
        let (dir, wanted) = (models_dir.clone(), requested.to_string());
        let target = delete_task(move || cleanup::resolve_local_model(&dir, &wanted))
            .await??
            .relative;

        let external = self.is_external();
        let serving = !external && {
            let state = self.state();
            state
                .active_model
                .iter()
                .chain(&state.loaded_models)
                .any(|m| model_ids_match(m, &target))
        };
        let stopped = match serving {
            true => Some(self.stop_to_delete().await?),
            false => None,
        };
        // The hold travels with the work: a caller that goes away does not end it early.
        let doomed = target.clone();
        let (report, hold) =
            delete_task(move || (cleanup::delete_local_model(&models_dir, &doomed), hold)).await?;
        let report = report?;

        if !external {
            let mut state = self.state();
            let gone = |m: &String| model_ids_match(m, &target);
            if state.active_model.as_ref().is_some_and(gone) {
                state.active_model = None;
            }
            state.loaded_models.retain(|m| !gone(m));
            state.server_models.retain(|m| !gone(m));
            if state.process.is_some() {
                state.deleted_models.push(target);
            }
        }
        drop((stopped, hold));
        if let Some(server) = self.server().filter(|_| self.status().running) {
            if let Err(error) = server.call(Method::POST, "/admin/api/reload", None).await {
                tracing::warn!(%error, "the server did not rescan its models after deletion");
            }
        }
        Ok(report)
    }

    /// Remove all locally installed models and partial download staging folders.
    /// Refuses while any download is in progress, and stops the managed engine first.
    pub async fn delete_all_models(&self) -> Result<ModelCleanupReport> {
        let hold = DeleteHold::new(&self.inner.transfers, None)?;
        let _stopped = match self.is_external() {
            true => None,
            false => Some(self.stop_to_delete().await?),
        };
        let models_dir = self.inner.config.models_dir.clone();
        let (report, _hold) =
            delete_task(move || (cleanup::delete_all_local_models(&models_dir), hold)).await?;
        report
    }

    /// Stop the managed engine and forget its model before its files go, including a crashed
    /// one whose automatic restart is still pending. It cannot start again until the returned
    /// guard is dropped.
    async fn stop_to_delete(&self) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        self.state().model_epoch += 1;
        self.stop().await?;
        let lifecycle = self.inner.lifecycle.lock().await;
        // A start that slipped in between.
        if self.state().process.is_some() {
            self.terminate().await?;
        }
        self.state().active_model = None;
        Ok(lifecycle)
    }

    /// Tells the models deleted under the running engine, which it may list until it restarts,
    /// from those on disk.
    fn deleted_under_engine(&self) -> impl Fn(&str) -> bool {
        let deleted = self.state().deleted_models.clone();
        let installed = match deleted.is_empty() {
            true => Vec::new(),
            false => scan_models_dir(&self.inner.config.models_dir),
        };
        move |id| {
            deleted.iter().any(|m| model_ids_match(m, id))
                && !installed.iter().any(|m| model_ids_match(&m.relative, id))
        }
    }

    async fn fetch_model(&self, repo_id: &str, progress: &ProgressSink) -> Result<()> {
        let (owner, name) = download::split_repo_id(repo_id)?;
        let claim = Claim::new(&self.inner.transfers, repo_id)?;
        let external = self.external_url().is_some();
        let local = self.inner.config.models_dir.join(owner).join(name);
        if !external && validate_model_dir(&local).is_ok() && !download_in_progress(&local) {
            return Ok(());
        }
        // `dade` does not download; Didactum fetches for it.
        if external {
            let server = self
                .server()
                .ok_or_else(|| {
                    LocalEngineError::Unavailable(format!("{} is not running", self.serving_name()))
                })?;
            let poll = Duration::from_secs(1);
            let stall = self.download_stall;
            match download::through_server(
                &server,
                repo_id,
                progress,
                poll,
                stall,
                claim.subscribe(),
            )
            .await?
            {
                AdminOutcome::Done => {
                    drop(claim);
                    let _ = server.call(Method::POST, "/admin/api/reload", None).await;
                    return Ok(());
                }
                AdminOutcome::Unsupported(why) => {
                    tracing::warn!(%why, external, "the server cannot download; fetching directly");
                }
            }
        }

        let models_dir = &self.inner.config.models_dir;
        download::direct(
            &self.hf_endpoint,
            repo_id,
            models_dir,
            progress,
            &self.download_retry,
            &self.metadata_retry,
            claim.subscribe(),
        )
        .await?;
        // The files are in place: from here there is nothing left to cancel.
        drop(claim);
        if let Some(server) = self.server().filter(|_| self.status().running) {
            if let Err(error) = server.call(Method::POST, "/admin/api/reload", None).await {
                tracing::warn!(%error, "the server did not rescan its models");
            }
        }
        Ok(())
    }

    /// All non-helper model IDs advertised by the running server (loaded and unloaded on disk).
    pub fn server_models(&self) -> Vec<String> {
        self.state().server_models.clone()
    }

    /// Whether a server was set aside for the built-in engine, so discovery stays off.
    #[doc(hidden)]
    pub fn prefers_managed(&self) -> bool {
        self.state().prefer_managed
    }

    /// True when bound to an externally managed server rather than Didactum's child process.
    pub fn is_external(&self) -> bool {
        self.external_url().is_some()
    }

    /// Query the running server for its model list and resolve `requested` against exact,
    /// case-insensitive, or leaf-segment (`owner/name` <-> `name`) matches.
    async fn resolve_server_model_id(server: &Server, requested: &str) -> Option<String> {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok((200, val)) = server.call(Method::GET, "/v1/models/status", None).await {
            candidates.extend(extract_all_status_models(&val));
        }
        if let Ok((200, val)) = server.call(Method::GET, "/v1/models", None).await {
            for id in val["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str())
            {
                if !candidates.iter().any(|c| c == id) {
                    candidates.push(id.to_string());
                }
            }
        }
        match_server_model_id(&candidates, requested)
    }

    /// Restart a running managed server process so it rescans `models_dir` on boot.
    async fn restart_to_rescan_models(&self) -> Result<bool> {
        tracing::info!("restarting the managed server so it rescans newly downloaded models");
        self.restart_managed().await
    }

    /// Restart the managed server, if one is running.
    async fn restart_managed(&self) -> Result<bool> {
        let generation = self.state().generation;
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.state().process.is_none() {
            return Ok(false);
        }
        self.terminate().await?;
        if let Err(error) = self.launch(generation).await {
            let mut state = self.state();
            if state.generation == generation {
                state.last_error = Some(error.to_string());
            }
            return Err(error);
        }
        Ok(true)
    }

    /// (watchdog pid, engine pid) of the managed server, for diagnostics.
    pub fn process_ids(&self) -> Option<(u32, u32)> {
        self.state().process.as_ref().map(ManagedProcess::pids)
    }

    /// Close the watchdog pipe without stopping, as the death of this app would.
    #[doc(hidden)]
    pub fn close_watchdog_stdin(&self) {
        if let Some(process) = self.state().process.as_mut() {
            process.close_stdin();
        }
    }

    fn signal_pending_heal_backoff(&self, kind: BackoffCancel) {
        let control = self
            .inner
            .heal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .backoff
            .as_ref()
            .map(|b| Arc::clone(&b.control));
        if let Some(control) = control {
            control.signal(kind);
        }
    }

    fn aborted_heal_outcome(&self, generation: u64) -> HealOutcome {
        let state = self.state();
        if state.discovered.is_some() {
            HealOutcome::NotManaged
        } else if state.stopped_by_user || state.generation != generation {
            HealOutcome::UserStopped
        } else {
            HealOutcome::Healthy
        }
    }

    async fn wait_for_pending_backoff(&self, pending: PendingBackoff, expedite: bool) -> HealOutcome {
        if expedite {
            pending.control.signal(BackoffCancel::Expedite);
        }
        pending.control.wait_done().await;
        self.reap();
        if let Some(url) = self.configured_external_url() {
            return self.reattach_external(&url).await;
        }
        let state = self.state();
        if state.discovered.is_some() {
            HealOutcome::NotManaged
        } else if state.stopped_by_user || state.generation != pending.generation {
            HealOutcome::UserStopped
        } else if state.process.is_some() || self.inner.lifecycle.try_lock().is_err() {
            HealOutcome::Healthy
        } else {
            HealOutcome::Failed(
                state
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "the engine did not come back after an automatic restart".into()),
            )
        }
    }

    /// Restart a managed server that crashed or whose GPU hung, or re-attach a configured external one that
    /// came back. Never touches a server the user stopped, never downloads, and in Strict
    /// Offline Mode contacts nothing but loopback. Restarts go through the circuit breaker
    /// of [`HealPolicy`]; each one, and each opening of the circuit, is reported as a fault.
    pub async fn heal_if_crashed(&self) -> HealOutcome {
        if !self.is_external() {
            self.stop_if_hung().await;
        }
        self.heal_if_crashed_inner(false).await
    }

    async fn heal_if_crashed_inner(&self, expedite: bool) -> HealOutcome {
        self.reap();
        if let Some(url) = self.configured_external_url() {
            return self.reattach_external(&url).await;
        }
        // A start, stop or restart is under way; it owns the server right now.
        if self.inner.lifecycle.try_lock().is_err() {
            return HealOutcome::Healthy;
        }
        let generation = {
            let state = self.state();
            if state.discovered.is_some() || !state.ever_started {
                return HealOutcome::NotManaged;
            }
            if state.stopped_by_user {
                return HealOutcome::UserStopped;
            }
            if state.process.is_some() {
                return HealOutcome::Healthy;
            }
            state.generation
        };
        let existing = {
            self.inner
                .heal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .backoff
                .as_ref()
                .filter(|b| b.generation == generation)
                .cloned()
        };
        if let Some(pending) = existing {
            return self.wait_for_pending_backoff(pending, expedite).await;
        }

        enum NextStep<'a> {
            Done(HealOutcome),
            LaunchNow {
                _recovery: tokio::sync::MutexGuard<'a, ()>,
                attempt: u32,
                model_epoch: u64,
                prev_active: Option<String>,
            },
            SleepThenLaunch {
                attempt: u32,
                delay: Duration,
                model_epoch: u64,
                prev_active: Option<String>,
                control: Arc<BackoffControl>,
                guard: BackoffGuard<'a>,
            },
        }

        let step = {
            let _recovery = self.inner.recovery.lock().await;
            let pending = self
                .inner
                .heal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .backoff
                .as_ref()
                .filter(|b| b.generation == generation)
                .cloned();
            if let Some(pending) = pending {
                drop(_recovery);
                return self.wait_for_pending_backoff(pending, expedite).await;
            }
            let pre = {
                let state = self.state();
                if state.discovered.is_some() {
                    Some(HealOutcome::NotManaged)
                } else if state.stopped_by_user || state.generation != generation {
                    Some(HealOutcome::UserStopped)
                } else if state.process.is_some() {
                    Some(HealOutcome::Healthy)
                } else {
                    None
                }
            };
            if let Some(outcome) = pre {
                NextStep::Done(outcome)
            } else {
                // The crash leaves `active_model` intact; the relaunch may re-pick a default over it.
                let (model_epoch, prev_active) = {
                    let state = self.state();
                    (state.model_epoch, state.active_model.clone())
                };
                let mut tracker = self
                    .inner
                    .heal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match tracker.admit(Instant::now(), &self.heal_policy) {
                    Admission::Open { newly, restarts } => {
                        drop(tracker);
                        drop(_recovery);
                        if newly {
                            tracing::warn!(
                                restarts,
                                "the engine keeps crashing; automatic restarts paused"
                            );
                            self.report(LocalEngineFault::HealCircuitOpen { restarts });
                        }
                        NextStep::Done(HealOutcome::CircuitOpen)
                    }
                    Admission::Restart { attempt, delay } if delay.is_zero() => {
                        drop(tracker);
                        NextStep::LaunchNow {
                            _recovery,
                            attempt,
                            model_epoch,
                            prev_active,
                        }
                    }
                    Admission::Restart { attempt, delay } => {
                        tracker.next_backoff_id = tracker.next_backoff_id.wrapping_add(1);
                        let id = tracker.next_backoff_id;
                        let control = Arc::new(BackoffControl::new());
                        tracker.backoff = Some(PendingBackoff {
                            id,
                            generation,
                            control: Arc::clone(&control),
                        });
                        let guard = BackoffGuard {
                            heal: &self.inner.heal,
                            id,
                            control: Arc::clone(&control),
                        };
                        drop(tracker);
                        drop(_recovery);
                        NextStep::SleepThenLaunch {
                            attempt,
                            delay,
                            model_epoch,
                            prev_active,
                            control,
                            guard,
                        }
                    }
                }
            }
        };

        let (attempt, model_epoch, prev_active, launch_result) = match step {
            NextStep::Done(outcome) => return outcome,
            NextStep::LaunchNow {
                _recovery,
                attempt,
                model_epoch,
                prev_active,
            } => {
                let _lifecycle = self.inner.lifecycle.lock().await;
                self.reap();
                {
                    let state = self.state();
                    if state.discovered.is_some() {
                        return HealOutcome::NotManaged;
                    }
                    if state.stopped_by_user || state.generation != generation {
                        return HealOutcome::UserStopped;
                    }
                    if state.process.is_some() {
                        return HealOutcome::Healthy;
                    }
                }
                let res = self.launch(generation).await;
                drop(_lifecycle);
                drop(_recovery);
                (attempt, model_epoch, prev_active, res)
            }
            NextStep::SleepThenLaunch {
                attempt,
                delay,
                model_epoch,
                prev_active,
                control,
                guard,
            } => {
                tracing::warn!(
                    attempt,
                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "the engine crashed; restarting it"
                );
                let wake_reason = tokio::select! {
                    biased;
                    reason = control.wait_wake() => Some(reason),
                    () = tokio::time::sleep(delay) => None,
                };
                if wake_reason == Some(BackoffCancel::Abort) {
                    drop(guard);
                    return self.aborted_heal_outcome(generation);
                }
                let _recovery = self.inner.recovery.lock().await;
                if control.cancel_reason() == Some(BackoffCancel::Abort) {
                    drop(_recovery);
                    drop(guard);
                    return self.aborted_heal_outcome(generation);
                }
                let _lifecycle = self.inner.lifecycle.lock().await;
                self.reap();
                {
                    let state = self.state();
                    if state.discovered.is_some() {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::NotManaged;
                    }
                    if state.stopped_by_user || state.generation != generation {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::UserStopped;
                    }
                    if state.process.is_some() {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::Healthy;
                    }
                }
                let res = self.launch(generation).await;
                drop(_lifecycle);
                drop(_recovery);
                drop(guard);
                (attempt, model_epoch, prev_active, res)
            }
        };

        match launch_result {
            Ok(()) => {
                self.report(LocalEngineFault::SelfHealed { attempt });
                self.reload_model(generation, model_epoch, prev_active).await;
                HealOutcome::Healed { attempt }
            }
            Err(error) => {
                let why = error.to_string();
                let mut state = self.state();
                if state.generation == generation {
                    state.last_error = Some(why.clone());
                }
                drop(state);
                tracing::warn!(attempt, "the engine did not come back after an automatic restart");
                HealOutcome::Failed(why)
            }
        }
    }

    /// Load `model` into the running server and make it active again, so a restart does not
    /// leave the learner's weights cold. Best effort: a failure is logged, not raised.
    async fn reload_model(&self, generation: u64, model_epoch: u64, model: Option<String>) {
        let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
            return;
        };
        {
            let state = self.state();
            if state.generation != generation || state.model_epoch != model_epoch {
                return;
            }
        }
        let Some(server) = self.server() else {
            return;
        };
        let path = format!("/v1/models/{}/load", encode_segment(&model));
        match server
            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
            .await
        {
            Ok((200, _)) => {
                let mut state = self.state();
                if state.generation == generation && state.model_epoch == model_epoch {
                    state.active_model = Some(model.clone());
                    if !state.loaded_models.iter().any(|m| m == &model) {
                        state.loaded_models.push(model);
                    }
                }
            }
            Ok((status, _)) => {
                tracing::warn!(model = %model, status, "could not reload the active model");
            }
            Err(error) => {
                tracing::warn!(model = %model, %error, "could not reload the active model");
            }
        }
    }

    /// Remember the learner's stored model before the server is up, so a first start loads it.
    pub fn restore_active_model(&self, model: Option<String>) {
        let mut state = self.state();
        if state.active_model.as_deref().is_none_or(|m| m.trim().is_empty()) {
            state.active_model = model.filter(|m| !m.trim().is_empty());
        }
        drop(state);
        if self.chose_on_device() {
            self.detach_server();
        }
    }

    /// Start an installed managed server that is not running and was not stopped by the
    /// user, then load the remembered model. Returns whether a start happened.
    pub async fn ensure_started(&self) -> Result<bool> {
        let started = self.warm().await;
        *self.startup_probed() = None;
        started
    }

    async fn warm(&self) -> Result<bool> {
        let model = self.state().active_model.clone();
        // Here as well as at launch: a Mac on a connected server never launches.
        self.sweep_legacy_installs();
        if self.external_url().is_some() || self.engine_for(model.as_deref()).is_none() {
            return Ok(false);
        }
        {
            let state = self.state();
            if state.stopped_by_user || state.discovered.is_some() {
                return Ok(false);
            }
        }
        let (generation, model_epoch, prev) = {
            let _recovery = self.inner.recovery.lock().await;
            if self.status().running {
                return Ok(false);
            }
            let (generation, model_epoch, prev) = {
                let state = self.state();
                (state.generation, state.model_epoch, state.active_model.clone())
            };
            self.start().await?;
            (generation, model_epoch, prev)
        };
        self.reload_model(generation, model_epoch, prev).await;
        Ok(true)
    }

    /// Whether a turn can go straight out: a server is up and nothing is starting or loading.
    pub fn is_serving(&self) -> bool {
        let up = self.base_url().is_some();
        up && !self.state().loading && self.inner.recovery.try_lock().is_ok()
    }

    /// Wait up to `limit` for a server that can take a turn: restart one that crashed or was
    /// never warmed, let a start and its model reload finish, and sit out `loading`.
    /// `false` when there is nothing to wait for or `limit` passed.
    pub async fn await_ready(&self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        tokio::time::timeout_at(deadline, self.ready_or_hopeless())
            .await
            .unwrap_or(false)
    }

    async fn ready_or_hopeless(&self) -> bool {
        let mut unreachable_since = None;
        loop {
            // Detached, so a caller that gives up never cancels a launch halfway.
            let this = self.clone();
            let _ = tokio::spawn(async move { this.recover().await }).await;
            let generation = self.state().generation;
            let Some(server) = self.server() else {
                return false;
            };
            let limit = tokio::time::Instant::now() + self.probe_deadline;
            match probe(&server, limit).await.0 {
                HealthProbe::Ready {
                    default_model,
                    version,
                    gpu_stalled,
                } => {
                    // Records that loading is over, and the models a turn chooses from.
                    let stale = {
                        let state = self.state();
                        gpu_stalled || state.loading || state.loaded_models.is_empty()
                    };
                    if stale {
                        let health = HealthProbe::Ready {
                            default_model,
                            version,
                            gpu_stalled,
                        };
                        self.apply(generation, &server, health, limit).await;
                    }
                    if gpu_stalled && !self.is_external() {
                        continue;
                    }
                    return true;
                }
                HealthProbe::Loading => unreachable_since = None,
                // It answers, just not on `/health`.
                HealthProbe::Down(_) if server.call(Method::GET, "/health", None).await.is_ok() => {
                    return true;
                }
                // A server of ours that is alive will listen. Anyone else's gets a short grace.
                HealthProbe::Down(_) => {
                    let since = *unreachable_since.get_or_insert_with(Instant::now);
                    if self.state().process.is_none() && since.elapsed() >= EXTERNAL_GRACE {
                        return false;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Bring a server up if none is, after any start or reload already under way.
    async fn recover(&self) {
        self.signal_pending_heal_backoff(BackoffCancel::Expedite);
        drop(self.inner.recovery.lock().await);
        drop(self.inner.lifecycle.lock().await);
        // A crash goes through the circuit breaker; only a never-started server starts afresh.
        if self.heal_if_crashed_inner(true).await == HealOutcome::NotManaged {
            if let Err(error) = self.ensure_started().await {
                tracing::warn!(%error, "could not start the engine for a turn");
            }
        }
    }

    async fn reattach_external(&self, url: &str) -> HealOutcome {
        let (stopped, connected, offline) = {
            let state = self.state();
            (state.stopped_by_user, state.connected, state.offline_mode)
        };
        if stopped {
            return HealOutcome::UserStopped;
        }
        if connected {
            return HealOutcome::Healthy;
        }
        if offline && !http::is_loopback_url(url) {
            return HealOutcome::Offline;
        }
        let status = self.refresh_health().await;
        if status.running {
            HealOutcome::Reattached
        } else {
            HealOutcome::Failed(
                status
                    .last_error
                    .unwrap_or_else(|| "the connected server is not reachable".into()),
            )
        }
    }

    /// Every `interval`, notice a managed server that died or hung and heal it (see
    /// [`Self::heal_if_crashed`]), until `cancel` completes. `changed` hears the status whenever
    /// the server went down, came back, or entered or left safe mode, a turn's own restart
    /// included. The loop borrows this supervisor, so a spawned loop keeps the server's owner
    /// alive until cancelled.
    pub async fn run_self_heal_loop(
        &self,
        interval: Duration,
        changed: impl Fn(LocalEngineStatus),
        cancel: impl Future<Output = ()>,
    ) {
        tokio::pin!(cancel);
        let seen = |status: &LocalEngineStatus| (status.running, status.safe_mode);
        let mut last = seen(&self.status());
        loop {
            tokio::select! {
                biased;
                () = &mut cancel => return,
                () = tokio::time::sleep(interval) => {}
            }
            let outcome = tokio::select! {
                biased;
                () = &mut cancel => return,
                outcome = self.heal_if_crashed() => outcome,
            };
            match &outcome {
                HealOutcome::Healed { attempt } => {
                    tracing::info!(attempt, "the engine is back after a crash");
                }
                HealOutcome::Reattached => tracing::info!("the external server is back"),
                HealOutcome::Failed(_) => tracing::debug!("engine self-heal did not succeed"),
                _ => {}
            }
            let status = self.status();
            let restarted = matches!(outcome, HealOutcome::Healed { .. } | HealOutcome::Reattached);
            if restarted || seen(&status) != last {
                last = seen(&status);
                changed(status);
            }
        }
    }
}

/// Run disk work of a deletion off the async runtime.
async fn delete_task<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| LocalEngineError::Internal(format!("delete task failed: {e}")))
}

/// A GET bounded by what is left of a probe's budget.
async fn get_by(
    server: &Server,
    path: &str,
    deadline: tokio::time::Instant,
) -> Result<(u16, serde_json::Value)> {
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    let limit = left.min(Duration::from_secs(10));
    server.call_within(Method::GET, path, None, limit).await
}

async fn probe(
    server: &Server,
    deadline: tokio::time::Instant,
) -> (HealthProbe, Option<EngineKind>) {
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    match server
        .call_within(Method::GET, "/health", None, left.min(Duration::from_secs(5)))
        .await
    {
        Ok((status, body)) => (
            DadeEngine.parse_health(status, body.to_string().as_bytes()),
            discover::server_engine(&body),
        ),
        Err(error) => (HealthProbe::Down(error.to_string()), None),
    }
}

/// Collect all non-helper models from `/v1/models/status` (both loaded and unloaded on disk).
fn extract_all_status_models(value: &serde_json::Value) -> Vec<String> {
    value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["is_helper"] != true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect()
}

fn match_server_model_id(candidates: &[String], requested: &str) -> Option<String> {
    if let Some(exact) = candidates.iter().find(|c| c.as_str() == requested) {
        return Some(exact.clone());
    }
    if let Some(ci) = candidates.iter().find(|c| c.eq_ignore_ascii_case(requested)) {
        return Some(ci.clone());
    }
    let req_leaf = requested.rsplit('/').next().unwrap_or(requested);
    candidates
        .iter()
        .find(|c| c.rsplit('/').next().unwrap_or(c).eq_ignore_ascii_case(req_leaf))
        .cloned()
}

fn models_dir_has_model(models_dir: &Path, model_id: &str) -> bool {
    let req_leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    scan_models_dir(models_dir).into_iter().any(|m| {
        m.id.eq_ignore_ascii_case(model_id)
            || m.relative.eq_ignore_ascii_case(model_id)
            || m.id.eq_ignore_ascii_case(req_leaf)
    })
}

/// Collect loaded models from `/v1/models/status`. If no model is currently
/// loaded (lazy-loading servers), include non-helper available models.
fn extract_status_models(value: &serde_json::Value) -> Vec<String> {
    let entries = value["models"].as_array().into_iter().flatten();
    let loaded: Vec<String> = entries
        .clone()
        .filter(|m| m["loaded"] == true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    if !loaded.is_empty() {
        return loaded;
    }
    entries
        .filter(|m| m["is_helper"] != true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect()
}

fn unsupported_model(model_id: &str) -> LocalEngineError {
    LocalEngineError::Unavailable(format!(
        concat!(protocol::brand_display!(), " Engine cannot run {} yet; choose another model"),
        model_short_name(model_id)
    ))
}

fn choose_port(host: &str, preferred: u16) -> Result<u16> {
    let host = match host {
        "0.0.0.0" | "::" => Ipv4Addr::LOCALHOST.to_string(),
        host => host.to_string(),
    };
    let free = |port: u16| {
        TcpStream::connect((host.as_str(), port)).is_err()
            && TcpListener::bind((host.as_str(), port)).is_ok()
    };
    if preferred != 0 && free(preferred) {
        return Ok(preferred);
    }
    TcpListener::bind((host.as_str(), 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(LocalEngineError::io("find a free port"))
}

fn new_api_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{KEY_PREFIX}{}", hex::encode(bytes))
}

fn encode_segment(segment: &str) -> String {
    segment
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Extract parenthesized memory sizes like `(21.92GB)` or `(15.06 GiB)` from a server's 507 detail string.
fn extract_parenthesized_sizes(detail: &str) -> Vec<String> {
    let mut sizes = Vec::new();
    let bytes = detail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            if let Some(close_rel) = detail[i + 1..].find(')') {
                let inner = detail[i + 1..i + 1 + close_rel].trim();
                let lower = inner.to_ascii_lowercase();
                let unit_len = if lower.ends_with("gib") || lower.ends_with("mib") {
                    3
                } else if lower.ends_with("gb") || lower.ends_with("mb") {
                    2
                } else {
                    0
                };
                if unit_len > 0 {
                    let num_part = inner[..inner.len() - unit_len].trim();
                    if !num_part.is_empty()
                        && num_part.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    {
                        if let Ok(val) = num_part.parse::<f64>() {
                            let unit = if lower.ends_with("mb") || lower.ends_with("mib") {
                                "MB"
                            } else {
                                "GB"
                            };
                            sizes.push(format!("{val:.1} {unit}"));
                        }
                    }
                }
                i += close_rel + 2;
                continue;
            }
        }
        i += 1;
    }
    sizes
}

fn parse_size_gb(formatted: &str) -> Option<f64> {
    let trimmed = formatted.trim();
    if let Some(gb) = trimmed.strip_suffix(" GB") {
        gb.trim().parse::<f64>().ok()
    } else if let Some(mb) = trimmed.strip_suffix(" MB") {
        mb.trim().parse::<f64>().ok().map(|v| v / 1024.0)
    } else {
        None
    }
}

/// What a server says of a switch before it is made.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SwitchPlan {
    /// An older server has no such route: the room is made for it.
    Unsupported,
    /// The server makes the room itself.
    Fits,
    /// It cannot, whatever it unloads. Its reason, if it gave one.
    NeedsMoreMemory(Option<String>),
}

impl SwitchPlan {
    fn parse(body: &serde_json::Value) -> Self {
        if !body.is_object() {
            return Self::Unsupported;
        }
        let refused = body["fit_class"].as_str() == Some("needs_more_memory")
            || body["fits"].as_bool() == Some(false)
            || body["can_load"].as_bool() == Some(false);
        if !refused {
            return Self::Fits;
        }
        let reason = ["reason", "detail", "message"].iter().find_map(|key| body[*key].as_str());
        Self::NeedsMoreMemory(reason.map(str::to_string))
    }
}

/// Translate a server's raw HTTP 507 memory-guard detail into a clear, jargon-free message for learners.
fn friendly_oom_message(model_id: &str, detail: &str) -> String {
    let display = model_id.rsplit('/').next().unwrap_or(model_id);
    let sizes = extract_parenthesized_sizes(detail);
    let is_ultra_compact = display.to_ascii_lowercase().contains("qwen3.5-4b");
    if sizes.len() >= 2 {
        let low_headroom = parse_size_gb(&sizes[1]).is_some_and(|gb| gb < 5.0);
        if low_headroom && !is_ultra_compact {
            format!(
                "not enough memory to load {display} (needs {}, {} available). Close other apps or try Qwen 3.5 4B (3.1 GB).",
                sizes[0], sizes[1]
            )
        } else {
            format!(
                "not enough memory to load {display} (needs {}, {} available). Close other apps or choose a smaller model.",
                sizes[0], sizes[1]
            )
        }
    } else {
        format!(
            "not enough memory to load {display}. Close other apps or choose a smaller model."
        )
    }
}

#[cfg(test)]
mod learner_tests {
    use super::*;

    #[test]
    fn the_heal_circuit_reopens_once_the_oldest_restart_leaves_the_window() {
        let policy = HealPolicy::default();
        let mut tracker = HealTracker::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let restart = |attempt, delay| Admission::Restart { attempt, delay: Duration::from_secs(delay) };
        assert_eq!(tracker.admit(at(0), &policy), restart(1, 2));
        assert_eq!(tracker.admit(at(60), &policy), restart(2, 5));
        assert_eq!(tracker.admit(at(120), &policy), restart(3, 15));
        assert_eq!(tracker.admit(at(180), &policy), Admission::Open { newly: true, restarts: 3 });
        assert_eq!(tracker.admit(at(599), &policy), Admission::Open { newly: false, restarts: 3 });
        // Ten minutes after the first restart, one slot is free again.
        assert_eq!(tracker.admit(at(600), &policy), restart(3, 15));
    }

    #[test]
    fn the_log_ring_keeps_the_newest_30_lines_with_minted_keys_masked() {
        let ring = LogRing::new();
        for n in 0..45 {
            ring.push(&format!("line {n}\n\n"));
        }
        ring.push("auth didactum-0123456789abcdef0123456789abcdef ok; didactum-app stays");
        let lines = ring.snapshot();
        assert_eq!(lines.len(), LOG_RING_LINES);
        assert_eq!(lines[0], "line 16", "the oldest lines were evicted");
        assert_eq!(lines[29], "auth <api-key> ok; didactum-app stays");
        assert_eq!(ring.try_snapshot(), lines);
    }

    #[test]
    fn the_log_tail_drops_a_leading_fragment_and_keeps_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local-engine.log");
        let body: String = (0..5000).map(|n| format!("log line {n}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let tail = read_log_tail(&path, LOG_RING_LINES);
        assert_eq!(tail.len(), LOG_RING_LINES);
        assert_eq!(tail.last().map(String::as_str), Some("log line 4999"));
        assert!(read_log_tail(&dir.path().join("missing.log"), 5).is_empty());
    }

    #[test]
    fn friendly_oom_message_strips_backend_jargon() {
        let raw = "Model 'Qwen4-35B-A3B-oQ4e-mtp' (21.92GB) does not fit under the dynamic memory ceiling (15.06GB). Close other apps to free RAM (macOS and other apps leave the server 15.06GB of the 29.00GB static cap, and the server itself uses 211.38MB of that), raise memory_guard_tier (safe -> balanced -> aggressive), or use a smaller model.";
        let msg = friendly_oom_message("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", raw);
        assert_eq!(
            msg,
            "not enough memory to load Qwen4-35B-A3B-oQ4e-mtp (needs 21.9 GB, 15.1 GB available). Close other apps or choose a smaller model."
        );
        assert!(!msg.contains("memory_guard_tier"));
        assert!(!msg.contains("static cap"));

        let fallback = friendly_oom_message("Qwen4-35B-A3B-oQ4e-mtp", "out of memory");
        assert_eq!(
            fallback,
            "not enough memory to load Qwen4-35B-A3B-oQ4e-mtp. Close other apps or choose a smaller model."
        );

        let compact_raw = "Model 'gemma-4-12B-it-MLX-4bit' (6.59GB) does not fit under the dynamic memory ceiling (1.61GB). Close other apps to free RAM";
        let compact_msg = friendly_oom_message("lmstudio-community/gemma-4-12B-it-MLX-4bit", compact_raw);
        assert_eq!(
            compact_msg,
            "not enough memory to load gemma-4-12B-it-MLX-4bit (needs 6.6 GB, 1.6 GB available). Close other apps or try Qwen 3.5 4B (3.1 GB)."
        );
    }

    #[tokio::test]
    async fn backoff_control_mark_done_before_wait_done_does_not_hang() {
        let control = BackoffControl::new();
        control.mark_done();
        tokio::time::timeout(std::time::Duration::from_millis(200), control.wait_done())
            .await
            .expect("wait_done() after mark_done() with zero receivers must not hang");
    }
}
